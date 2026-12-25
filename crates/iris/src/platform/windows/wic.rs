//! Native Windows Imaging Component (WIC) thumbnail decoder.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Arc;

use gpui::RenderImage;
use windows::Win32::{
    Foundation::GENERIC_READ,
    Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICBitmapDecoder, IWICBitmapSource,
        IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
        WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    },
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    },
};
use windows::core::{Interface, PCWSTR};

use crate::platform::{apply_exif_orientation, valid_thumbnail_source};

unsafe fn decode_thumbnail_from_decoder(
    factory: &IWICImagingFactory,
    decoder: &IWICBitmapDecoder,
    orientation: u16,
    max_dim: u32,
) -> Option<Arc<RenderImage>> {
    // SAFETY: Caller ensures COM is initialized and all interfaces stay within this thread/scope.
    unsafe {
        let frame = decoder.GetFrame(0).ok()?;
        let source: IWICBitmapSource = frame.cast().ok()?;
        let (mut sw, mut sh) = (0u32, 0u32);
        source.GetSize(&mut sw, &mut sh).ok()?;
        if !valid_thumbnail_source(sw.into(), sh.into()) {
            return None;
        }
        let long = sw.max(sh);
        let (dw, dh) = if long > max_dim {
            let ratio = max_dim as f64 / long as f64;
            (
                (sw as f64 * ratio).round().max(1.) as u32,
                (sh as f64 * ratio).round().max(1.) as u32,
            )
        } else {
            (sw, sh)
        };
        // Prefer a bounded embedded thumbnail when it has enough pixels
        // for the request and preserves the source aspect ratio.
        let (source, sw, sh) = frame
            .GetThumbnail()
            .ok()
            .and_then(|thumbnail| {
                let (mut w, mut h) = (0u32, 0u32);
                thumbnail.GetSize(&mut w, &mut h).ok()?;
                if !valid_thumbnail_source(w.into(), h.into()) || w < dw || h < dh {
                    return None;
                }
                let ratio_error =
                    (i64::from(w) * i64::from(sh) - i64::from(h) * i64::from(sw)).unsigned_abs();
                (ratio_error <= u64::from(long)).then_some((thumbnail, w, h))
            })
            .unwrap_or((source, sw, sh));
        let scaled: IWICBitmapSource = if (dw, dh) != (sw, sh) {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&source, dw, dh, WICBitmapInterpolationModeFant)
                .ok()?;
            scaler.cast().ok()?
        } else {
            source
        };
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &scaled,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeCustom,
        )
        .ok()?;
        let stride = dw.checked_mul(4)?;
        let total = (stride as usize).checked_mul(dh as usize)?;
        let mut pixels = vec![0u8; total];
        conv.CopyPixels(std::ptr::null(), stride, &mut pixels)
            .ok()?;
        let buf = image::RgbaImage::from_raw(dw, dh, pixels)?;
        let buf = if orientation != 1 {
            apply_exif_orientation(image::DynamicImage::ImageRgba8(buf), orientation).into_rgba8()
        } else {
            buf
        };
        Some(Arc::new(RenderImage::new([image::Frame::new(buf)])))
    }
}

/// Fast native WIC thumbnail decoder (supports embedded EXIF thumbnails,
/// hardware-friendly downscaling, and system HEIC/WebP codecs when installed).
pub(in crate::platform) fn decode_thumbnail_wic(
    path: &Path,
    max_dim: u32,
) -> Option<Arc<RenderImage>> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16 outliving `CreateDecoderFromFilename`; all COM
    // interfaces drop inside the closure before `CoUninitialize`.
    unsafe {
        let com_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = (|| -> Option<Arc<RenderImage>> {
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
            let orientation = iris_core::photo::exif_orientation(path);
            decode_thumbnail_from_decoder(&factory, &decoder, orientation, max_dim)
        })();
        if com_init {
            CoUninitialize();
        }
        res
    }
}

/// In-memory WIC thumbnail decoder for archive photos (zero temp files).
pub(in crate::platform) fn decode_thumbnail_wic_bytes(
    bytes: &[u8],
    max_dim: u32,
) -> Option<Arc<RenderImage>> {
    if bytes.is_empty() {
        return None;
    }
    // SAFETY: `bytes` outlives the WIC stream and decoder within this scope before `CoUninitialize`.
    unsafe {
        let com_init = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = (|| -> Option<Arc<RenderImage>> {
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
            let stream = factory.CreateStream().ok()?;
            stream.InitializeFromMemory(bytes).ok()?;
            let decoder = factory
                .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
                .ok()?;
            let orientation = iris_core::photo::exif_orientation_bytes(bytes, None);
            decode_thumbnail_from_decoder(&factory, &decoder, orientation, max_dim)
        })();
        if com_init {
            CoUninitialize();
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::decode_thumbnail_wic;

    #[test]
    fn wic_thumbnail_decoder_respects_exif_orientations_and_bgra_channels() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-media/photo");
        let o1 = root.join("exif/exif-o1.jpg");
        if !o1.is_file() {
            return;
        }
        let img_o1 = decode_thumbnail_wic(&o1, 160).expect("WIC decode exif-o1.jpg");
        let sz_o1 = img_o1.size(0);
        assert_eq!(
            (i32::from(sz_o1.width), i32::from(sz_o1.height)),
            (160, 107)
        );

        let img_o3 =
            decode_thumbnail_wic(&root.join("exif/exif-o3.jpg"), 160).expect("WIC decode exif-o3");
        let sz_o3 = img_o3.size(0);
        assert_eq!(
            (i32::from(sz_o3.width), i32::from(sz_o3.height)),
            (160, 107)
        );

        // EXIF orientations 6 (90° CW) and 8 (270° CW) must transpose 3000×2000 -> 107×160.
        for name in ["exif/exif-o6.jpg", "exif/exif-o8.jpg"] {
            let img = decode_thumbnail_wic(&root.join(name), 160).expect(name);
            let sz = img.size(0);
            assert_eq!(
                (i32::from(sz.width), i32::from(sz.height)),
                (107, 160),
                "unexpected oriented size for {name}"
            );
        }

        // Verify straight BGRA channel layout on pure sRGB red PNG (B≈0, G≈0, R≈255, A=255).
        let red_png = root.join("icc/red-srgb.png");
        if red_png.is_file() {
            let red = decode_thumbnail_wic(&red_png, 64).expect("WIC decode red-srgb.png");
            let bytes = red.as_bytes(0).expect("frame 0 bytes");
            assert!(
                bytes[0] < 5 && bytes[1] < 5 && bytes[2] > 250 && bytes[3] == 255,
                "expected BGRA pure red [0,0,255,255], got {:?}",
                &bytes[..4]
            );
        }

        // HEIC: succeeds with oriented dimensions when system HEIF WIC codec is present, or returns None cleanly.
        let heic_o6 = root.join("exif/heic-o6.heic");
        if heic_o6.is_file()
            && let Some(heic_img) = decode_thumbnail_wic(&heic_o6, 160)
        {
            let sz = heic_img.size(0);
            assert!(i32::from(sz.width) > 0 && i32::from(sz.height) > 0);
        }
    }
}
