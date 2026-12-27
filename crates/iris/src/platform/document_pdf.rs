//! Both native backends enforce the same bounds before they render or decode a page.
use std::io::Cursor;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result, ensure};
use gpui::RenderImage;
use image::{ImageFormat, ImageReader, Limits, RgbaImage};

#[cfg(target_os = "macos")]
use super::macos as native;
#[cfg(target_os = "windows")]
use super::windows as native;

const MAX_RENDER_EDGE: u32 = 2048;
pub(super) const MAX_ENCODED_PAGE_BYTES: usize = 64 * 1024 * 1024;

pub(super) fn check_page(count: usize, index: usize) -> Result<()> {
    ensure!(
        (1..=10_000).contains(&count),
        iris_core::document::DocumentError::PageCount
    );
    ensure!(index < count, "PDF page index is outside the document");
    Ok(())
}

pub(super) fn raster_size(width: f64, height: f64) -> Result<(u32, u32)> {
    ensure!(
        width.is_finite() && height.is_finite() && width > 0. && height > 0.,
        "PDF page has invalid dimensions"
    );
    let edge = f64::from(MAX_RENDER_EDGE);
    let pixels = |length: f64| (length / width.max(height) * edge).round().max(1.) as u32;
    Ok((pixels(width), pixels(height)))
}

pub(super) fn decode_page(encoded: &[u8], format: ImageFormat) -> Result<RgbaImage> {
    let mut reader = ImageReader::with_format(Cursor::new(encoded), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_RENDER_EDGE);
    limits.max_image_height = Some(MAX_RENDER_EDGE);
    limits.max_alloc = Some(MAX_ENCODED_PAGE_BYTES as u64);
    reader.limits(limits);
    Ok(reader
        .decode()
        .context("Could not decode the rendered PDF page")?
        .into_rgba8())
}

pub(crate) fn render_pdf_page(path: &Path, page_index: usize) -> Result<(usize, Arc<RenderImage>)> {
    let (count, mut rgba) = native::render_pdf_page(path, page_index)?;
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2); // GPUI expects straight BGRA.
    }
    Ok((count, Arc::new(RenderImage::new([image::Frame::new(rgba)]))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_pages_before_calling_native_renderers() {
        assert!(check_page(10_000, 9999).is_ok());
        for (count, index) in [(0, 0), (1, 1), (10_001, 0)] {
            assert!(check_page(count, index).is_err());
        }
        for invalid in [0., -1., f64::NAN, f64::INFINITY] {
            assert!(raster_size(invalid, 1.).is_err());
            assert!(raster_size(1., invalid).is_err());
        }
        assert_eq!(raster_size(16., 9.).unwrap(), (2048, 1152));
        assert_eq!(raster_size(1., f64::MAX).unwrap(), (1, 2048));
    }

    // Exercise PDFKit and Windows.Data.Pdf in the ordinary workspace test jobs.
    // Solid pages make the check independent of fonts and text antialiasing.
    #[test]
    fn native_renderer_selects_the_requested_page_and_returns_bgra() {
        use std::fmt::Write as _;
        let mut pdf = String::from("%PDF-1.4\n");
        let mut offsets = Vec::new();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] /MediaBox [0 0 160 90] /Resources << >> >>",
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>",
            "<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>",
        ];
        for object in objects {
            offsets.push(pdf.len());
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", offsets.len()).unwrap();
        }
        for color in ["1 0 0", "0 0 1"] {
            let paint = format!("{color} rg 0 0 160 90 re f\n");
            offsets.push(pdf.len());
            writeln!(
                pdf,
                "{} 0 obj\n<< /Length {} >>\nstream\n{paint}endstream\nendobj",
                offsets.len(),
                paint.len()
            )
            .unwrap();
        }
        let xref = pdf.len();
        pdf.push_str("xref\n0 7\n0000000000 65535 f \n");
        for offset in offsets {
            writeln!(pdf, "{offset:010} 00000 n ").unwrap();
        }
        writeln!(
            pdf,
            "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF"
        )
        .unwrap();
        let path = std::env::temp_dir().join(format!("Iris 页面 {}.pdf", std::process::id()));
        {
            use std::io::Write as _;
            std::fs::File::create_new(&path)
                .unwrap()
                .write_all(pdf.as_bytes())
                .unwrap();
        }
        let first = render_pdf_page(&path, 0);
        let second = render_pdf_page(&path, 1);
        let invalid = render_pdf_page(&path, 2);
        std::fs::remove_file(path).unwrap();
        assert!(invalid.is_err());
        for (result, channel) in [(first, 2), (second, 0)] {
            let (count, image) = result.unwrap();
            assert_eq!(count, 2);
            let size = image.size(0);
            let (w, h) = (i32::from(size.width), i32::from(size.height));
            assert!(w > h && w <= MAX_RENDER_EDGE as i32);
            let bytes = image.as_bytes(0).unwrap();
            let center = (h / 2 * w + w / 2) as usize * 4;
            assert!(bytes[center + channel] > 200 && bytes[center + 2 - channel] < 80);
        }
    }
}
