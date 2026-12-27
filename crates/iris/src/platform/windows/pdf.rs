//! Windows PDF rendering through the system Windows.Data.Pdf API.
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use image::ImageFormat;
use windows::Data::Pdf::{PdfDocument, PdfPageRenderOptions};
use windows::Graphics::Imaging::BitmapEncoder;
use windows::Storage::StorageFile;
use windows::Storage::Streams::{DataReader, InMemoryRandomAccessStream};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::core::{HSTRING, RuntimeType};
use windows_future::{AsyncStatus, IAsyncAction, IAsyncOperation};

const ASYNC_TIMEOUT: Duration = Duration::from_secs(45);
const MAX_ENCODED_PAGE_BYTES: u64 = 64 * 1024 * 1024;

struct WinRtApartment;

impl WinRtApartment {
    fn enter() -> Result<Self> {
        // Background rendering runs outside GPUI's window STA.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }
            .context("could not initialize the Windows Runtime apartment")?;
        Ok(Self)
    }
}

impl Drop for WinRtApartment {
    fn drop(&mut self) {
        // SAFETY: Balances the successful RoInitialize call on this worker thread.
        unsafe { RoUninitialize() };
    }
}

fn wait_action(action: &IAsyncAction) -> Result<()> {
    let deadline = Instant::now() + ASYNC_TIMEOUT;
    loop {
        match action
            .Status()
            .context("could not inspect the PDF operation")?
        {
            AsyncStatus::Completed => {
                return action.GetResults().context("PDF operation failed");
            }
            AsyncStatus::Canceled | AsyncStatus::Error => {
                return action
                    .GetResults()
                    .context("PDF operation was canceled or failed");
            }
            AsyncStatus::Started => {}
            _ => {}
        }
        if Instant::now() >= deadline {
            let _ = action.Cancel();
            bail!("Windows PDF operation timed out");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

fn wait_operation<T>(operation: &IAsyncOperation<T>) -> Result<T>
where
    T: RuntimeType + 'static,
{
    let deadline = Instant::now() + ASYNC_TIMEOUT;
    loop {
        match operation
            .Status()
            .context("could not inspect the PDF operation")?
        {
            AsyncStatus::Completed => {
                return operation.GetResults().context("PDF operation failed");
            }
            AsyncStatus::Canceled | AsyncStatus::Error => {
                return operation
                    .GetResults()
                    .context("PDF operation was canceled or failed");
            }
            AsyncStatus::Started => {}
            _ => {}
        }
        if Instant::now() >= deadline {
            let _ = operation.Cancel();
            bail!("Windows PDF operation timed out");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

pub(in crate::platform) fn render_pdf_page(
    path: &Path,
    page_index: usize,
    max_edge: u32,
) -> Result<(usize, u32, u32, Vec<u8>)> {
    let _apartment = WinRtApartment::enter()?;
    let path = path
        .to_str()
        .context("PDF path is not valid UTF-8 on Windows")?;
    let file = wait_operation(&StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?)?;
    let document = wait_operation(&PdfDocument::LoadFromFileAsync(&file)?)?;
    if document.IsPasswordProtected()? {
        bail!("Password-protected PDF documents are not supported yet");
    }
    let page_count = document.PageCount()? as usize;
    if page_count == 0 || page_count > 10_000 {
        bail!("PDF page count exceeds the 10,000 page limit");
    }
    if page_index >= page_count {
        bail!("PDF page index is outside the document");
    }

    let page = document.GetPage(page_index as u32)?;
    let size = page.Size()?;
    let source_width = f64::from(size.Width);
    let source_height = f64::from(size.Height);
    if !source_width.is_finite()
        || !source_height.is_finite()
        || source_width <= 0.0
        || source_height <= 0.0
    {
        bail!("PDF page has invalid dimensions");
    }
    let scale = f64::from(max_edge) / source_width.max(source_height);
    let width = (source_width * scale)
        .round()
        .clamp(1.0, f64::from(max_edge)) as u32;
    let height = (source_height * scale)
        .round()
        .clamp(1.0, f64::from(max_edge)) as u32;

    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(width)?;
    options.SetDestinationHeight(height)?;
    options.SetBitmapEncoderId(BitmapEncoder::PngEncoderId()?)?;
    let stream = InMemoryRandomAccessStream::new()?;
    wait_action(&page.RenderWithOptionsToStreamAsync(&stream, &options)?)?;

    let byte_count = stream.Size()?;
    if byte_count == 0 || byte_count > MAX_ENCODED_PAGE_BYTES || byte_count > u64::from(u32::MAX) {
        bail!("Rendered PDF page exceeds the supported image size");
    }
    let input = stream.GetInputStreamAt(0)?;
    let reader = DataReader::CreateDataReader(&input)?;
    wait_operation(&reader.LoadAsync(byte_count as u32)?)?;
    let mut encoded = vec![0u8; byte_count as usize];
    reader.ReadBytes(&mut encoded)?;
    let mut rgba = image::load_from_memory_with_format(&encoded, ImageFormat::Png)
        .context("Windows PDF renderer returned an unsupported image")?
        .to_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok((page_count, rgba.width(), rgba.height(), rgba.into_raw()))
}
