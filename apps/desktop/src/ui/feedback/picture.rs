//! One explicit picker selection. The background worker takes an immutable
//! snapshot. Never keep the source path or re-open it during export.
use super::{Appearance, pixels};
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

#[derive(Debug, Eq, PartialEq)]
pub(super) enum SelectionError {
    Invalid,
    TooLarge,
    Cancelled,
    Picker,
}

impl SelectionError {
    pub(super) fn message(self, a: Appearance) -> &'static str {
        macro_rules! msg {
            ($($v:ident => ($zh:literal, $en:literal);)+) => {
                match self { $(Self::$v => a.label($zh, $en),)+ }
            };
        }
        msg! {
            Invalid => ("请选择一张不超过 2 MiB 的静态 PNG 截图。", "Choose a static PNG screenshot up to 2 MiB.");
            TooLarge => ("截图尺寸过大或编码后超过 2 MiB，请裁剪后重试。", "The image is too large or exceeds 2 MiB after conversion. Crop it and try again.");
            Cancelled => ("已取消截图选择。", "Screenshot selection cancelled.");
            Picker => ("无法选择截图，请重新选择本机 PNG 文件。", "Could not select a screenshot. Try a local PNG file.");
        }
    }
}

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

pub(super) fn read(path: &Path, token: &CancelToken) -> Result<Selection, SelectionError> {
    if token.is_cancelled() {
        return Err(SelectionError::Cancelled);
    }
    use std::path::Component;
    if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
        return Err(SelectionError::Invalid);
    }
    let local = crate::startup::resolve_local(path).ok_or(SelectionError::Invalid)?;
    let path = local.as_path();
    let (bytes, stamp) = read_stamped_file_bounded(path, SCREENSHOT_BYTES)
        .ok()
        .flatten()
        .ok_or(SelectionError::Invalid)?;
    FileStamp::verify(path, Some(&stamp)).map_err(|_| SelectionError::Invalid)?;
    decode(&bytes, token)
}

fn decode(bytes: &[u8], token: &CancelToken) -> Result<Selection, SelectionError> {
    if token.is_cancelled() {
        return Err(SelectionError::Cancelled);
    }
    if bytes.len() > SCREENSHOT_BYTES {
        return Err(SelectionError::TooLarge);
    }
    let [width, height] = pixels::dimensions(bytes).ok_or(SelectionError::Invalid)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(64 * 1024 * 1024);
    let decoder =
        PngDecoder::with_limits(Cursor::new(bytes), limits).map_err(|_| SelectionError::Invalid)?;
    if decoder.dimensions() != (width, height)
        || decoder.is_apng().map_err(|_| SelectionError::Invalid)?
    {
        return Err(SelectionError::Invalid);
    }
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|_| SelectionError::Invalid)?
        .into_rgba8();
    if token.is_cancelled() {
        return Err(SelectionError::Cancelled);
    }
    pixels::flatten(image.as_mut());
    // Fresh pixels only: remove text, Exif, profiles, thumbnails and trailing
    // bytes. A fixed-size sink cannot allocate beyond the attachment quota.
    let mut encoded = vec![0; SCREENSHOT_BYTES];
    let mut sink = Cursor::new(encoded.as_mut_slice());
    PngEncoder::new_with_quality(&mut sink, CompressionType::Default, FilterType::Adaptive)
        .write_image(image.as_raw(), width, height, ExtendedColorType::Rgba8)
        .map_err(|_| SelectionError::TooLarge)?;
    let used = sink.position() as usize;
    encoded.truncate(used);
    if !encoded.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82") {
        return Err(SelectionError::TooLarge);
    }
    if token.is_cancelled() {
        return Err(SelectionError::Cancelled);
    }
    for px in image.as_mut().as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Ok(Selection {
        bgra: image,
        png: encoded.into(),
    })
}

#[cfg(test)]
impl Picture {
    /// Verify the two named members with the app's independent ZIP reader.
    /// Searching the whole ZIP for a PNG would also accept an unrelated
    /// extra member or a different image under the approved filename.
    pub(super) fn assert_export(&self, bytes: &[u8], text: &str) {
        use iris_app::resources::{ReadPurpose, ReadSource, ResourceId, archive::Archive};
        use std::time::{Duration, Instant};
        let source = ReadSource::from_bytes(
            ResourceId {
                profile: 1,
                account: 0,
                source: 1,
                object: 1,
                revision: 1,
                representation: 1,
            },
            Arc::from(bytes),
        );
        let grant = source
            .grant(
                ReadPurpose::Open,
                0..source.size(),
                Instant::now() + Duration::from_secs(10),
            )
            .unwrap();
        let archive = Archive::open(grant).unwrap();
        let entries = archive.entries().unwrap();
        assert_eq!(entries.len(), 2);
        let read = |name: &str, expected: &[u8]| {
            let index = entries.iter().position(|e| e.name == name).unwrap();
            let body = archive.read(index, expected.len()).unwrap();
            assert_eq!(body, expected);
            body
        };
        read("iris-feedback.txt", text.as_bytes());
        let png = read("screenshot.png", &self.png);
        let mut pixels = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(pixels.dimensions(), (self.width, self.height));
        for pixel in pixels.pixels_mut() {
            assert_eq!(pixel.0[3], 255);
            pixel.0.swap(0, 2);
        }
        assert_eq!(pixels.as_raw().as_slice(), self.image.as_bytes(0).unwrap());
    }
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
        let picture = selected.mount();
        let en = Appearance::default().with_english(true);
        for a in [Appearance::default(), en] {
            use super::super::render::picture_name;
            let pending = picture_name(a, &picture, true);
            let included = picture_name(a, &picture, false);
            assert!(pending.contains(a.label("尚未添加", "not attached")));
            assert!(included.contains(a.label("已添加", "Attached")));
            for label in [pending, included] {
                assert!(label.contains("2 × 1"));
                assert!(label.contains("1 KiB"));
            }
        }
    }

    #[test]
    fn replacing_the_picker_source_does_not_change_the_reviewed_zip_or_allow_overwrite() {
        use super::super::export::{Review, SaveError};
        use iris_app::{
            FeedbackPreview,
            diagnostics::{Diagnostics, Scope},
        };
        use std::fs;
        let owner = Diagnostics::new(Scope::Normal);
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("private-synthetic-filename.png");
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[11, 12, 13, 255], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        fs::write(&source, bytes).unwrap();
        let token = CancelToken::new();
        let selected = read(&source, &token).unwrap().mount();
        fs::write(&source, b"invalid replacement").unwrap();
        let report = FeedbackPreview::new("预览后的文字", &owner).unwrap();
        let review = Review::new(report, Some(selected.png.clone()));
        review.save(dir.path(), &token).unwrap();
        let path = dir.path().join("iris-feedback.zip");
        let bytes = fs::read(&path).unwrap();
        selected.assert_export(&bytes, "预览后的文字");
        let name = b"private-synthetic-filename";
        assert!(!bytes.windows(name.len()).any(|part| part == name));
        let changed = FeedbackPreview::new("另一个报告", &owner).unwrap();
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
        let mut report = FeedbackPreview::new("检查这张截图", &owner).unwrap();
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
    fn picker_limits_apply_to_the_entire_file_even_when_the_png_prefix_decodes() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bounded.png");
        let mut bytes = Vec::new();
        PngEncoder::new(&mut bytes)
            .write_image(&[9, 71, 230, 255], 1, 1, ExtendedColorType::Rgba8)
            .unwrap();
        bytes.resize(SCREENSHOT_BYTES, 0);
        fs::write(&path, &bytes).unwrap();
        let token = CancelToken::new();
        let accepted = read(&path, &token).unwrap().mount();
        assert_eq!(accepted.image.as_bytes(0).unwrap(), &[230, 71, 9, 255]);
        assert!(accepted.png.len() < SCREENSHOT_BYTES);
        token.cancel();
        assert_eq!(read(&path, &token).err(), Some(SelectionError::Cancelled));
        bytes.push(0);
        fs::write(&path, &bytes).unwrap();
        assert_eq!(
            read(&path, &CancelToken::new()).err(),
            Some(SelectionError::Invalid)
        );
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn rejection_never_keeps_a_prefix_or_publishes_a_cancelled_selection() {
        let token = CancelToken::new();
        assert!(decode(&vec![0; SCREENSHOT_BYTES + 1], &token).is_err());
        assert!(decode(b"not a png", &token).is_err());
        token.cancel();
        assert_eq!(decode(b"", &token).err(), Some(SelectionError::Cancelled));
    }
}
