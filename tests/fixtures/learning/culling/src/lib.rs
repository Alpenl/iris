//! Request the host-owned photo comparison modal for the invoking window.
//! The host retains photos, ratings and explicit copy confirmations.
use iris_plugin_sdk::{
    api::v2::{ErrorCode, HostCommand, HostEvent, Id},
    serde_json::Value,
    ui::ModalBuilder,
};

const COMPARE: &str = "photo_compare";

fn handle(event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
    let HostEvent::Window {
        window,
        generation,
        body,
    } = event
    else {
        return Ok(Vec::new());
    };
    if window == Id(0) || generation.context == Id(0) || generation.seek != Id(0) {
        return Ok(Vec::new());
    }
    match *body {
        HostEvent::Command { id, snapshot: None } if id == COMPARE => {
            Ok(vec![ModalBuilder::new(COMPARE, "比较照片").into_command()])
        }
        _ => Ok(Vec::new()),
    }
}

iris_plugin_sdk::export_typed_plugin!(handle);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
