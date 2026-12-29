//! A two-line UTF-8 fixture for the experimental viewer.
//! Each invocation handles a fresh copy of the selected bytes.
use iris_plugin_sdk::{
    api::{v2::ErrorCode, validate_single_line},
    viewer::{ViewerInput, ViewerResult},
};

/// Show one of two lines. This tiny example requires the entire resource.
pub fn render(input: &ViewerInput, bytes: &[u8]) -> Result<ViewerResult, ErrorCode> {
    if input.offset.0 != 0 || input.size.0 != bytes.len() as u64 || bytes.len() > 256 {
        return Err(ErrorCode::Unsupported);
    }
    let content = std::str::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument)?;
    let (first, second) = content.split_once('\n').ok_or(ErrorCode::Unsupported)?;
    if first != "first" || second.trim().is_empty() || validate_single_line(second, 256).is_err() {
        return Err(ErrorCode::Unsupported);
    }
    let (text, locator, previous, next) = match input.locator.as_deref() {
        None | Some("line-1") => (first, "line-1", None, Some("line-2".into())),
        Some("line-2") => (second, "line-2", Some("line-1".into()), None),
        _ => return Err(ErrorCode::Unsupported),
    };
    Ok(ViewerResult::Display {
        title: "Two lines".into(),
        text: text.into(),
        locator: locator.into(),
        previous,
        next,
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
