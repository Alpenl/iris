//! macOS PDF rendering through PDFKit.
use crate::platform::document_pdf::{MAX_ENCODED_PAGE_BYTES, check_page, decode_page, raster_size};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use cocoa::base::{id, nil};
use cocoa::foundation::{NSRect, NSSize, NSString};
use objc::rc::autoreleasepool;
use objc::{class, msg_send, sel, sel_impl};

#[link(name = "PDFKit", kind = "framework")]
unsafe extern "C" {}

pub(in crate::platform) fn render_pdf_page(
    path: &Path,
    page_index: usize,
) -> Result<(usize, image::RgbaImage)> {
    let path = path
        .to_str()
        .context("PDF path is not valid UTF-8 on macOS")?;
    autoreleasepool(|| unsafe {
        let allocated_path: id = NSString::alloc(nil).init_str(path);
        let path_string: id = msg_send![allocated_path, autorelease];
        let url: id = msg_send![class!(NSURL), fileURLWithPath: path_string];
        let allocated: id = msg_send![class!(PDFDocument), alloc];
        let document: id = msg_send![allocated, initWithURL: url];
        if document.is_null() {
            bail!("PDFKit could not open this document");
        }
        let document: id = msg_send![document, autorelease];

        let locked: cocoa::base::BOOL = msg_send![document, isLocked];
        if locked != cocoa::base::NO {
            bail!(iris_core::document::DocumentError::Password);
        }
        let page_count: usize = msg_send![document, pageCount];
        check_page(page_count, page_index)?;
        let page: id = msg_send![document, pageAtIndex: page_index];
        if page.is_null() {
            bail!("PDFKit could not load the requested page");
        }
        let bounds: NSRect = msg_send![page, boundsForBox: 0usize];
        let (width, height) = raster_size(bounds.size.width, bounds.size.height)?;
        let thumbnail_size = NSSize::new(f64::from(width), f64::from(height));
        let thumbnail: id = msg_send![page, thumbnailOfSize: thumbnail_size forBox: 0usize];
        if thumbnail.is_null() {
            bail!("PDFKit could not rasterize the requested page");
        }
        let data: id = msg_send![thumbnail, TIFFRepresentation];
        if data.is_null() {
            bail!("PDFKit returned an empty page image");
        }
        let length: usize = msg_send![data, length];
        if length == 0 || length > MAX_ENCODED_PAGE_BYTES {
            bail!("Rendered PDF page exceeds the supported image size");
        }
        let bytes: *const u8 = msg_send![data, bytes];
        if bytes.is_null() {
            bail!("PDFKit returned an invalid image buffer");
        }
        let encoded = std::slice::from_raw_parts(bytes, length);
        Ok((page_count, decode_page(encoded, image::ImageFormat::Tiff)?))
    })
}
