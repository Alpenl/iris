//! Offline PDF candidate viewer using API 0.0.10 (`viewer.experiment = 1`).
//! Each invocation validates only the selected resource bytes supplied by the
//! host (`%PDF-1.` / `%PDF-2.` header and size <= 64 MiB); no file paths,
//! credentials, network access, or persistent guest state are retained.
use iris_plugin_sdk::{
    api::{
        v2::{ErrorCode, WireU64},
        validate_text,
    },
    viewer::{ViewerInput, ViewerResult},
};

const MAX_PDF_BYTES: u64 = 64 * 1024 * 1024;
const MIN_HEADER_LEN: usize = 8;
const HEADER_PROBE_LEN: u64 = 1024;
const LOCATOR: &str = "pdf-document";

fn parse_pdf_version(bytes: &[u8]) -> Result<(u8, u8), ErrorCode> {
    if !bytes.starts_with(b"%PDF-") {
        return Err(ErrorCode::Unsupported);
    }
    if bytes.len() < MIN_HEADER_LEN {
        return Err(ErrorCode::InvalidArgument);
    }
    let major = bytes[5];
    let dot = bytes[6];
    let minor = bytes[7];
    if !matches!(major, b'1' | b'2') || dot != b'.' || !minor.is_ascii_digit() {
        return Err(ErrorCode::InvalidArgument);
    }
    if let Some(&after) = bytes.get(8)
        && !matches!(after, b'\r' | b'\n' | b' ' | b'\t' | b'%')
    {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok((major, minor))
}

/// Validate a selected PDF resource and return structured viewer metadata.
pub fn render(input: &ViewerInput, bytes: &[u8]) -> Result<ViewerResult, ErrorCode> {
    if input.size.0 < MIN_HEADER_LEN as u64 || input.size.0 > MAX_PDF_BYTES {
        return Err(ErrorCode::Unsupported);
    }
    if input.offset.0 != 0 {
        return Err(ErrorCode::Unsupported);
    }
    if let Some(locator) = input.locator.as_deref()
        && locator != LOCATOR
    {
        return Err(ErrorCode::Unsupported);
    }
    if bytes.len() < MIN_HEADER_LEN {
        return Ok(ViewerResult::Read {
            offset: WireU64(0),
            len: input.size.0.min(HEADER_PROBE_LEN) as u32,
        });
    }
    let (major, minor) = parse_pdf_version(bytes)?;
    let text = format!(
        "format=pdf\nversion={}.{}\nsize_bytes={}",
        major as char, minor as char, input.size.0
    );
    validate_text(&text, 32 * 1024).map_err(|_| ErrorCode::InvalidArgument)?;
    Ok(ViewerResult::Display {
        title: "PDF 文档".into(),
        text,
        locator: LOCATOR.into(),
        previous: None,
        next: None,
    })
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use iris_plugin_sdk::{
        api::v2::{ErrorCode, HostCommand, HostEvent},
        client::WasmHost,
        serde_json::Value,
        viewer,
    };

    fn handle(event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
        viewer::dispatch(&mut WasmHost, event, super::render)
    }

    iris_plugin_sdk::export_typed_plugin!(handle);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
