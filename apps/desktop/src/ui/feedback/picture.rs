//! One explicit picker selection. The background worker takes an immutable
//! snapshot. Never keep the source path or re-open it during export.
use super::pixels;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, Limits, RgbaImage,
    codecs::png::{CompressionType, FilterType, PngDecoder, PngEncoder},
};
use iris_base::{
    fs_util::{FileStamp, read_stamped_file_bounded},
    rt::CancelToken,
};
use iris_data::feedback::SCREENSHOT_BYTES;
use std::{io::Cursor, path::Path, sync::Arc};

const INVALID: &str = "请选择一张不超过 2 MiB 的静态 PNG 截图。";
const SIZE: &str = "截图尺寸过大或编码后超过 2 MiB，请裁剪后重试。";
const CANCELLED: &str = "已取消截图选择。";

pub(super) struct Picture {
    pub image: Arc<gpui::RenderImage>,
    pub png: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
}

pub(super) struct Selection {
    bgra: RgbaImage,
    png: Arc<[u8]>,
}

impl Selection {
    pub fn mount(self) -> Picture {
        let (width, height) = self.bgra.dimensions();
        Picture {
            width,
            height,
            png: self.png,
            image: Arc::new(gpui::RenderImage::new([image::Frame::new(self.bgra)])),
        }
    }
}

pub(super) fn read(path: &Path, token: &CancelToken) -> Result<Selection, &'static str> {
    if token.is_cancelled() {
        return Err(CANCELLED);
    }
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(INVALID);
    }
    let local = crate::startup::resolve_local(path).ok_or(INVALID)?;
    let path = local.as_path();
    let (bytes, stamp) = read_stamped_file_bounded(path, SCREENSHOT_BYTES)
        .ok()
        .flatten()
        .ok_or(INVALID)?;
    FileStamp::verify(path, Some(&stamp)).map_err(|_| INVALID)?;
    decode(&bytes, token)
}

fn decode(bytes: &[u8], token: &CancelToken) -> Result<Selection, &'static str> {
    if token.is_cancelled() {
        return Err(CANCELLED);
    }
    if bytes.len() > SCREENSHOT_BYTES {
        return Err(SIZE);
    }
    let [width, height] = pixels::dimensions(bytes).ok_or(INVALID)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(64 * 1024 * 1024);
    let decoder = PngDecoder::with_limits(Cursor::new(bytes), limits).map_err(|_| INVALID)?;
    if decoder.dimensions() != (width, height) || decoder.is_apng().map_err(|_| INVALID)? {
        return Err(INVALID);
    }
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|_| INVALID)?
        .into_rgba8();
    if token.is_cancelled() {
        return Err(CANCELLED);
    }
    pixels::flatten(image.as_mut());
    // Fresh pixels only: remove text, Exif, profiles, thumbnails and trailing
    // bytes. A fixed-size sink cannot allocate beyond the attachment quota.
    let mut encoded = vec![0; SCREENSHOT_BYTES];
    let mut sink = Cursor::new(encoded.as_mut_slice());
    PngEncoder::new_with_quality(&mut sink, CompressionType::Default, FilterType::Adaptive)
        .write_image(image.as_raw(), width, height, ExtendedColorType::Rgba8)
        .map_err(|_| SIZE)?;
    let used = sink.position() as usize;
    encoded.truncate(used);
    if !encoded.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") {
        return Err(SIZE);
    }
    if token.is_cancelled() {
        return Err(CANCELLED);
    }
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Ok(Selection {
        bgra: image,
        png: encoded.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_strips_unseen_bytes_and_matches_the_exact_export_pixels() {
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(
                &[1, 2, 3, 0, 22, 33, 44, 255],
                2,
                1,
                ExtendedColorType::Rgba8,
            )
            .unwrap();
        bytes.extend_from_slice(b"synthetic-private-tag");
        let selected = decode(&bytes, &CancelToken::new()).unwrap();
        assert_eq!(
            selected.bgra.as_raw(),
            &[255, 255, 255, 255, 44, 33, 22, 255]
        );
        assert!(
            !selected
                .png
                .windows(21)
                .any(|s| s == b"synthetic-private-tag")
        );
        let actual = image::load_from_memory(&selected.png).unwrap().into_rgba8();
        assert_eq!(actual.as_raw(), &[255, 255, 255, 255, 22, 33, 44, 255]);
    }

    #[test]
    fn replacing_the_picker_source_does_not_change_the_reviewed_zip_or_allow_overwrite() {
        use super::super::export::{Review, SaveError};
        use iris_app::FeedbackPreview;
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("private-synthetic-filename.png");
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[11, 12, 13, 255], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        fs::write(&source, bytes).unwrap();
        let token = CancelToken::new();
        let selected = read(&source, &token).unwrap();
        fs::write(&source, b"invalid replacement").unwrap();
        let report = FeedbackPreview::new("预览后的文字").unwrap();
        let snapshot = selected.png.as_ref();
        let review = Review::new(report, Some(selected.png.clone()));
        review.save(dir.path(), &token).unwrap();
        let path = dir.path().join("iris-feedback.zip");
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.windows(snapshot.len()).any(|part| part == snapshot));
        let name = b"private-synthetic-filename";
        assert!(!bytes.windows(name.len()).any(|part| part == name));
        let changed = FeedbackPreview::new("另一个报告").unwrap();
        assert_eq!(
            Review::new(changed, Some(selected.png.clone())).save(dir.path(), &token),
            Err(SaveError::Exists)
        );
        assert_eq!(bytes, fs::read(path).unwrap());
    }

    #[test]
    fn revoked_review_never_leaves_a_zip_text_fallback_or_staging_file() {
        use super::super::export::{Review, SaveError};
        use iris_app::{
            FeedbackPreview,
            diagnostics::{Diagnostics, Fault, Scope},
        };
        let dir = tempfile::tempdir().unwrap();
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[5, 6, 7, 255], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        let snapshot = decode(&bytes, &CancelToken::new()).unwrap();
        let mut owner = Diagnostics::new(Scope::Normal);
        owner.record_error(Fault::Open);
        let mut report = FeedbackPreview::new("检查这张截图").unwrap();
        assert!(report.include_errors(&owner));
        let review = Arc::new(Review::new(report, Some(snapshot.png)));
        let pending = review.for_picker(&owner).unwrap();
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert_eq!(
            review.save(dir.path(), &cancelled),
            Err(SaveError::Cancelled)
        );
        owner.record_error(Fault::Audio);
        let stale = pending.upgrade().unwrap();
        assert_eq!(
            stale.save(dir.path(), &CancelToken::new()),
            Err(SaveError::Cancelled)
        );
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn rejection_never_keeps_a_prefix_or_publishes_a_cancelled_selection() {
        let token = CancelToken::new();
        assert!(decode(&vec![0; SCREENSHOT_BYTES + 1], &token).is_err());
        assert!(decode(b"not a png", &token).is_err());
        token.cancel();
        assert_eq!(decode(b"", &token).err(), Some(CANCELLED));
    }
}
