//! Bounded WIC and WebP decoding. No COM object or borrowed memory crosses to the render thread.

use std::fs::File;
use std::io::{BufReader, Read, Seek};
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use image::ImageFormat;
use iris_core::geometry::OrientationTransform;
use windows::Win32::Foundation::GENERIC_READ;
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatBmp, GUID_ContainerFormatJpeg,
    GUID_ContainerFormatPng, GUID_WICPixelFormat8bppGray, GUID_WICPixelFormat8bppIndexed,
    GUID_WICPixelFormat24bppBGR, GUID_WICPixelFormat32bppBGRA, GUID_WICPixelFormat32bppPBGRA,
    IWICBitmapFrameDecode, IWICBitmapSource, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom, WICColorContextExifColorSpace,
    WICColorContextProfile, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::{Interface, PCWSTR};

use super::ComScope;
use crate::platform::{
    ComInitAction, MAX_SOURCE_DIM, classify_com_init_hr, valid_thumbnail_source,
};

const MAX_BYTES: u32 = 200 << 20;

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
    if max_edge == 0 || !valid_thumbnail_source(w.into(), h.into()) {
        return None;
    }
    let long = w.max(h);
    let edge = max_edge.min(8192).min(long);
    let scale = |n: u32| ((n * edge + long / 2) / long).max(1);
    let size = (scale(w), scale(h));
    (size.0.checked_mul(size.1)?.checked_mul(4)? <= MAX_BYTES).then_some(size)
}

/// WIC's PNG decoder can expose an APNG as just its first frame. Check the container
/// before entering WIC, with the same bounded header reader used by the image crate.
fn still_format(path: &Path) -> Option<ImageFormat> {
    let mut file = File::open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 256 << 20 {
        return None;
    }
    let mut signature = [0; 12];
    file.read_exact(&mut signature).ok()?;
    match image::guess_format(&signature).ok()? {
        format @ (ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Bmp) => Some(format),
        ImageFormat::Png => {
            file.rewind().ok()?;
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(8 << 20);
            limits.max_image_width = Some(MAX_SOURCE_DIM);
            limits.max_image_height = Some(MAX_SOURCE_DIM);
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
            GUID_WICPixelFormat32bppBGRA,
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

/// WIC's WebP extension is optional. Keep untagged RGB and RGBA stills on
/// the same native plane to avoid a cold mpv handoff just for opaque images.
/// Premultiply before scaling, just as WIC does for PNG.
fn still_webp(
    path: &Path,
    original: (u32, u32),
    size: (u32, u32),
    exif: OrientationTransform,
) -> Option<PhotoPixels> {
    use image::{DynamicImage, ImageDecoder, codecs::webp::WebPDecoder};
    let file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    let mut input = BufReader::new(file);
    // Reject even unrecognized profiles. No need to allocate an ICC payload
    // just to discover that a colour-managed fallback is required.
    if length > 256 << 20 || crate::platform::webp_metadata(&mut input, length)?.has_icc {
        return None;
    }
    input.rewind().ok()?;
    let decoder = WebPDecoder::new(input).ok()?;
    if decoder.has_animation()
        || decoder.dimensions() != original
        // Bound the full four-channel plane before decoding, even for RGB
        // input (three bytes per pixel) and downscaled previews.
        || u64::from(original.0) * u64::from(original.1) * 4 > 32 << 20
    {
        return None;
    }
    let mut pixels = DynamicImage::from_decoder(decoder).ok()?.into_rgba8();
    crate::platform::photo::premultiply_bgra(pixels.as_mut());
    if original != size {
        pixels = image::imageops::thumbnail(&pixels, size.0, size.1);
    }
    let bytes = pixels.into_raw();
    Some(PhotoPixels {
        source: exif.transformed_dimensions(original.0, original.1),
        size: exif.transformed_dimensions(size.0, size.1),
        bytes: bytes.len() as u64,
        exif,
        bgra: bytes.into_boxed_slice(),
    })
}

pub(crate) fn decode_photo(path: &Path, max_edge: u32) -> Option<PhotoPixels> {
    let format = still_format(path)?;
    let header = iris_core::photo::probe(path);
    let original = header.size?;
    let (w, h) = scaled_size(original, max_edge)?;
    let exif = header.normalized_orientation();
    let container = match format {
        ImageFormat::Bmp if !header.bmp_requires_mpv => GUID_ContainerFormatBmp,
        ImageFormat::Jpeg => GUID_ContainerFormatJpeg,
        ImageFormat::Png => GUID_ContainerFormatPng,
        ImageFormat::WebP if header.colour.is_none() => {
            return still_webp(path, original, (w, h), exif);
        }
        _ => return None,
    };
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    // SAFETY: Balance only successful initializations. All interfaces drop before the scope.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    let _scope = ComScope(match classify_com_init_hr(hr.0) {
        ComInitAction::ProceedAndUninit => true,
        ComInitAction::ProceedWithoutUninit => false,
        ComInitAction::Abort => return None,
    });
    // SAFETY: The filename stays alive and NUL-terminated. Both the frame and output
    // buffer sizes are checked before CopyPixels, whose byte count must fit in a UINT.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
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
        let mut source = if container == GUID_ContainerFormatBmp {
            frame.cast::<IWICBitmapSource>().ok()?
        } else {
            srgb(&factory, &frame, header.colour.is_some())?
        };
        if (w, h) != original {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&source, w, h, WICBitmapInterpolationModeFant)
                .ok()?;
            source = scaler.cast().ok()?;
        }
        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let pitch = w.checked_mul(4)?;
        let total = pitch.checked_mul(h)?;
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(total as usize).ok()?;
        bgra.resize(total as usize, 0);
        converter
            .CopyPixels(std::ptr::null(), pitch, &mut bgra)
            .ok()?;
        Some(PhotoPixels {
            source: exif.transformed_dimensions(sw, sh),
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

    use super::{File, PhotoPixels, decode_photo, scaled_size};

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
        for (size, edge) in [
            ((0, 1), 1),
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
        bmp[28] = 32;
        assert!(decode(&bmp, 32).is_none());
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

        // RGB fits in 32 MiB at 4096 x 2049, but the full BGRA plane does not.
        data[21..25].copy_from_slice(&(4095_u32 | (2048 << 14)).to_le_bytes());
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
