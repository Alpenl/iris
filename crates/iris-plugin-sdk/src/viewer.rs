//! Experimental selected-resource viewer for API 0.0.10, experiment 1.
//! The host checks the user's grant and supplies one bounded blob per request.

use crate::client::Host;
use iris_api::v2::{ErrorCode, HostCommand, HostEvent};
pub use iris_api::v2::{ViewerInput, ViewerResult, ViewerSpec};

/// Handle one window-scoped input in a typed event callback.
///
/// The renderer receives the requested byte range and its metadata. Its blob
/// handle has already been consumed. Return a display or a read within the
/// same resource. Each read gets a fresh callback and request ID. Keep no
/// guest state between requests. The host enforces the aggregate read budget.
///
/// Non-viewer events yield no commands. Errors never generate a partial reply.
pub fn dispatch<T>(
    host: &mut impl Host,
    event: HostEvent<T>,
    render: impl FnOnce(&ViewerInput, &[u8]) -> Result<ViewerResult, ErrorCode>,
) -> Result<Vec<HostCommand>, ErrorCode> {
    let (window, body) = match event {
        HostEvent::Window { window, body, .. } => (window, *body),
        HostEvent::ViewerInput { .. } => return Err(ErrorCode::OutOfWindow),
        _ => return Ok(Vec::new()),
    };
    let input = match body {
        HostEvent::ViewerInput { input } if window.0 != 0 => input,
        HostEvent::Window { .. } | HostEvent::ViewerInput { .. } => {
            return Err(ErrorCode::OutOfWindow);
        }
        _ => return Ok(Vec::new()),
    };
    input.validate().map_err(|_| ErrorCode::InvalidArgument)?;
    let bytes = host.take_blob(input.blob)?;
    if bytes.len() != input.len as usize {
        return Err(ErrorCode::RangeInvalid);
    }
    let result = render(&input, &bytes)?;
    result
        .validate_for(&input)
        .map_err(|_| ErrorCode::InvalidArgument)?;
    Ok(vec![HostCommand::ViewerResult {
        request_id: input.request_id,
        result,
    }])
}
