//! Bounded native PDF rasterization shared by the document presenter.
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use gpui::RenderImage;

const MAX_RENDER_EDGE: u32 = 2048;
const MAX_DOCUMENT_PAGES: usize = 10_000;

pub(crate) fn render_pdf_page(
    path: &Path,
    page_index: usize,
) -> Result<(usize, Arc<RenderImage>)> {
    #[cfg(target_os = "windows")]
    let (page_count, width, height, bgra) =
        super::windows::render_pdf_page(path, page_index, MAX_RENDER_EDGE)?;
    #[cfg(target_os = "macos")]
    let (page_count, width, height, bgra) =
        super::macos::render_pdf_page(path, page_index, MAX_RENDER_EDGE)?;

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    anyhow::bail!("Native PDF rendering is not available on this platform");

    if page_count == 0 || page_count > MAX_DOCUMENT_PAGES {
        anyhow::bail!("PDF page count exceeds the 10,000 page limit");
    }
    let image = super::render_image_from_bgra(width, height, bgra)
        .context("could not construct the PDF page image")?;
    Ok((page_count, image))
}
