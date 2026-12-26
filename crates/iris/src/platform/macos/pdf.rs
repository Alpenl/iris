//! macOS PDF rendering through PDFKit.
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use cocoa::base::{id, nil};
use cocoa::foundation::{NSRect, NSSize, NSString};
use objc::rc::autoreleasepool;
use objc::{class, msg_send, sel, sel_impl};

#[link(name = "PDFKit", kind = "framework")]
unsafe extern "C" {}

pub(super) fn render_pdf_page(
    path: &Path,
    page_index: usize,
    max_edge: u32,
) -> Result<(usize, u32, u32, Vec<u8>)> {
    let path = path
        .to_str()
        .context("PDF path is not valid UTF-8 on macOS")?
        .to_owned();
    autoreleasepool(|| unsafe {
        let allocated_path: id = NSString::alloc(nil).init_str(&path);
        let path_string: id = msg_send![allocated_path, autorelease];
        let url: id = msg_send![class!(NSURL), fileURLWithPath: path_string];
        let allocated: id = msg_send![class!(PDFDocument), alloc];
        let document: id = msg_send![allocated, initWithURL: url];
        if document.is_null() {
            bail!("PDFKit could not open this document");
        }
        let document: id = msg_send![document, autorelease];

        let locked: i8 = msg_send![document, isLocked];
        if locked != 0 {
            bail!("Password-protected PDF documents are not supported yet");
        }
        let page_count: usize = msg_send![document, pageCount];
        if page_count == 0 || page_count > 10_000 {
            bail!("PDF page count exceeds the 10,000 page limit");
        }
        if page_index >= page_count {
            bail!("PDF page index is outside the document");
        }
        let page: id = msg_send![document, pageAtIndex: page_index];
        if page.is_null() {
            bail!("PDFKit could not load the requested page");
        }
        let bounds: NSRect = msg_send![page, boundsForBox: 0usize];
        let source_width = bounds.size.width.max(1.0);
        let source_height = bounds.size.height.max(1.0);
        let scale = f64::from(max_edge) / source_width.max(source_height);
        let width = (source_width * scale).round().clamp(1.0, f64::from(max_edge)) as u32;
        let height = (source_height * scale).round().clamp(1.0, f64::from(max_edge)) as u32;

        let thumbnail_size = NSSize::new(f64::from(width), f64::from(height));
        let thumbnail: id =
            msg_send![page, thumbnailOfSize: thumbnail_size forBox: 0usize];
        if thumbnail.is_null() {
            bail!("PDFKit could not rasterize the requested page");
        }
        let data: id = msg_send![thumbnail, TIFFRepresentation];
        if data.is_null() {
            bail!("PDFKit returned an empty page image");
        }
        let length: usize = msg_send![data, length];
        if length == 0 || length > 64 * 1024 * 1024 {
            bail!("Rendered PDF page exceeds the supported image size");
        }
        let bytes: *const u8 = msg_send![data, bytes];
        if bytes.is_null() {
            bail!("PDFKit returned an invalid image buffer");
        }
        let encoded = std::slice::from_raw_parts(bytes, length);
        let mut rgba = image::load_from_memory_with_format(encoded, image::ImageFormat::Tiff)
            .context("PDFKit returned an unsupported image")?
            .to_rgba8();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel.swap(0, 2);
        }
        Ok((page_count, rgba.width(), rgba.height(), rgba.into_raw()))
    })
}
