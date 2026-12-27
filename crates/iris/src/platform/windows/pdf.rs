//! Windows PDF rendering through the system Windows.Data.Pdf API.
use crate::platform::document_pdf::{MAX_ENCODED_PAGE_BYTES, check_page, decode_page, raster_size};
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
use windows::core::{HSTRING, Interface, RuntimeType};
use windows_future::{AsyncStatus, IAsyncInfo, IAsyncOperation};

const ASYNC_TIMEOUT: Duration = Duration::from_secs(45);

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

fn wait_for(operation: &impl Interface) -> Result<()> {
    let info = operation.cast::<IAsyncInfo>()?;
    let deadline = Instant::now() + ASYNC_TIMEOUT;
    while info.Status()? == AsyncStatus::Started {
        if Instant::now() >= deadline {
            let _ = info.Cancel();
            bail!("Windows PDF operation timed out");
        }
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn wait_operation<T: RuntimeType + 'static>(operation: &IAsyncOperation<T>) -> Result<T> {
    wait_for(operation)?;
    operation.GetResults().context("PDF operation failed")
}

pub(in crate::platform) fn render_pdf_page(
    path: &Path,
    page_index: usize,
) -> Result<(usize, image::RgbaImage)> {
    let _apartment = WinRtApartment::enter()?;
    let path = path
        .to_str()
        .context("PDF path is not valid UTF-8 on Windows")?;
    let file = wait_operation(&StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?)?;
    let document = wait_operation(&PdfDocument::LoadFromFileAsync(&file)?)?;
    if document.IsPasswordProtected()? {
        bail!(iris_core::document::DocumentError::Password);
    }
    let page_count = document.PageCount()? as usize;
    check_page(page_count, page_index)?;
    let page = document.GetPage(page_index as u32)?;
    let size = page.Size()?;
    let (width, height) = raster_size(f64::from(size.Width), f64::from(size.Height))?;
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth(width)?;
    options.SetDestinationHeight(height)?;
    options.SetBitmapEncoderId(BitmapEncoder::PngEncoderId()?)?;
    let stream = InMemoryRandomAccessStream::new()?;
    let render = page.RenderWithOptionsToStreamAsync(&stream, &options)?;
    wait_for(&render)?;
    render
        .GetResults()
        .context("Windows could not render the page")?;
    page.Close()?;

    let byte_count = stream.Size()?;
    if byte_count == 0 || byte_count > MAX_ENCODED_PAGE_BYTES as u64 {
        bail!("Rendered PDF page exceeds the supported image size");
    }
    let input = stream.GetInputStreamAt(0)?;
    let reader = DataReader::CreateDataReader(&input)?;
    wait_operation(&reader.LoadAsync(byte_count as u32)?)?;
    let mut encoded = vec![0u8; byte_count as usize];
    reader.ReadBytes(&mut encoded)?;
    Ok((page_count, decode_page(&encoded, ImageFormat::Png)?))
}
