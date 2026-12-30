//! Windows WinRT `Windows.Data.Pdf` offline renderer running inside a
//! host-created zero-capability AppContainer + Job Object. Uses
//! `InMemoryRandomAccessStream` (zero temporary files) and verifies its own
//! AppContainer kernel token BEFORE emitting READY or reading any PDF bytes.
use crate::protocol::{
    FAILED, Frame, MAX_EDGE, MAX_INPUT_BYTES, MAX_PAGES, PAGE_NUMBER, PASSWORD, SIZE,
    scaled_dimensions,
};
use std::ffi::c_void;
use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Graphics::Imaging::{
        BitmapAlphaMode, BitmapDecoder, BitmapEncoder, BitmapPixelFormat, BitmapTransform,
        ColorManagementMode, ExifOrientationMode,
    },
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream},
    UI::Color,
    Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        token: *mut c_void,
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
}

fn verify_appcontainer_token() -> Result<(), u8> {
    const TOKEN_QUERY: u32 = 8;
    const TOKEN_IS_APP_CONTAINER: u32 = 29;
    const TOKEN_CAPABILITIES: u32 = 30;

    let mut token: *mut c_void = std::ptr::null_mut();
    // SAFETY: querying current process token with TOKEN_QUERY.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0
        || token.is_null()
    {
        return Err(10);
    }
    struct TokenGuard(*mut c_void);
    impl Drop for TokenGuard {
        fn drop(&mut self) {
            // SAFETY: valid token handle returned by OpenProcessToken.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
    let guard = TokenGuard(token);

    let mut is_ac: u32 = 0;
    let mut returned: u32 = 0;
    // SAFETY: buffer is exact size of DWORD for TokenIsAppContainer.
    let ok = unsafe {
        GetTokenInformation(
            guard.0,
            TOKEN_IS_APP_CONTAINER,
            (&mut is_ac as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
            &mut returned,
        )
    };
    if ok == 0 || is_ac == 0 {
        return Err(11);
    }

    // Ensure zero capabilities are granted to this AppContainer.
    let mut caps = [0u8; 256];
    let mut caps_len: u32 = 0;
    // SAFETY: TokenCapabilities writes a TOKEN_GROUPS header whose first DWORD is GroupCount.
    let ok_caps = unsafe {
        GetTokenInformation(
            guard.0,
            TOKEN_CAPABILITIES,
            caps.as_mut_ptr().cast(),
            caps.len() as u32,
            &mut caps_len,
        )
    };
    if ok_caps == 0 || caps_len < 4 {
        return Err(12);
    }
    let group_count = u32::from_ne_bytes([caps[0], caps[1], caps[2], caps[3]]);
    if group_count != 0 {
        return Err(13);
    }
    Ok(())
}

pub struct Backend;

impl Backend {
    pub fn init_and_seal() -> Result<Self, u8> {
        verify_appcontainer_token()?;
        // SAFETY: initialize WinRT MTA once per worker process.
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        Ok(Self)
    }

    pub fn render(&self, pdf: &[u8], number: u32) -> Result<Frame, u8> {
        if number == 0 || (pdf.len() as u64) > MAX_INPUT_BYTES {
            return Err(SIZE);
        }
        render_winrt(pdf, number)
    }
}

fn render_winrt(pdf: &[u8], number: u32) -> Result<Frame, u8> {
    let input_stream = InMemoryRandomAccessStream::new().map_err(|_| FAILED)?;
    let out_handle = input_stream.GetOutputStreamAt(0).map_err(|_| FAILED)?;
    let writer = DataWriter::CreateDataWriter(&out_handle).map_err(|_| FAILED)?;
    writer.WriteBytes(pdf).map_err(|_| FAILED)?;
    writer
        .StoreAsync()
        .map_err(|_| FAILED)?
        .join()
        .map_err(|_| FAILED)?;
    writer
        .FlushAsync()
        .map_err(|_| FAILED)?
        .join()
        .map_err(|_| FAILED)?;
    let _ = writer.DetachStream();
    input_stream.Seek(0).map_err(|_| FAILED)?;

    let doc = match PdfDocument::LoadFromStreamAsync(&input_stream)
        .map_err(|_| FAILED)?
        .join()
    {
        Ok(doc) => doc,
        Err(err) => {
            // ERROR_WRONG_PASSWORD (0x8007052B) / ERROR_INVALID_PASSWORD (0x80070056) / E_ACCESSDENIED (0x80070005)
            let code = err.code().0 as u32;
            if matches!(code, 0x8007_052B | 0x8007_0056 | 0x8007_0005) {
                return Err(PASSWORD);
            }
            return Err(FAILED);
        }
    };
    if doc.IsPasswordProtected().unwrap_or(false) {
        return Err(PASSWORD);
    }
    let count = doc.PageCount().map_err(|_| FAILED)?;
    if !(1..=MAX_PAGES).contains(&count) {
        return Err(SIZE);
    }
    if number > count {
        return Err(PAGE_NUMBER);
    }
    let page = doc.GetPage(number - 1).map_err(|_| FAILED)?;
    let size = page.Size().map_err(|_| FAILED)?;
    let (width, height) =
        scaled_dimensions(f64::from(size.Width), f64::from(size.Height)).ok_or(FAILED)?;

    let options = PdfPageRenderOptions::new().map_err(|_| FAILED)?;
    options.SetDestinationWidth(width).map_err(|_| FAILED)?;
    options.SetDestinationHeight(height).map_err(|_| FAILED)?;
    options
        .SetBackgroundColor(Color {
            A: 255,
            R: 255,
            G: 255,
            B: 255,
        })
        .map_err(|_| FAILED)?;
    let png_id = BitmapEncoder::PngEncoderId().map_err(|_| FAILED)?;
    options.SetBitmapEncoderId(png_id).map_err(|_| FAILED)?;

    let rendered_stream = InMemoryRandomAccessStream::new().map_err(|_| FAILED)?;
    page.RenderWithOptionsToStreamAsync(&rendered_stream, &options)
        .map_err(|_| FAILED)?
        .join()
        .map_err(|_| FAILED)?;
    rendered_stream.Seek(0).map_err(|_| FAILED)?;

    let decoder = BitmapDecoder::CreateAsync(&rendered_stream)
        .map_err(|_| FAILED)?
        .join()
        .map_err(|_| FAILED)?;
    let pixel_w = decoder.PixelWidth().map_err(|_| FAILED)?;
    let pixel_h = decoder.PixelHeight().map_err(|_| FAILED)?;
    if !(1..=MAX_EDGE).contains(&pixel_w) || !(1..=MAX_EDGE).contains(&pixel_h) {
        return Err(FAILED);
    }
    let transform = BitmapTransform::new().map_err(|_| FAILED)?;
    let provider = decoder
        .GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8,
            BitmapAlphaMode::Premultiplied,
            &transform,
            ExifOrientationMode::IgnoreExifOrientation,
            ColorManagementMode::DoNotColorManage,
        )
        .map_err(|_| FAILED)?
        .join()
        .map_err(|_| FAILED)?;
    let raw = provider.DetachPixelData().map_err(|_| FAILED)?;
    let bgra = raw.as_slice().to_vec();
    let expected = (pixel_w as usize)
        .checked_mul(pixel_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or(FAILED)?;
    if bgra.len() != expected {
        return Err(FAILED);
    }

    let text = crate::text::extract_page_text(pdf, number);
    Ok(Frame {
        count,
        width: pixel_w,
        height: pixel_h,
        bgra,
        text,
    })
}
