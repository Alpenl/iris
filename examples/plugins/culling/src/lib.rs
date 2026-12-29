//! Request a comparison for the invoking window. The host keeps the photos,
//! checks rating permissions and confirms any copy with the user.
use iris_plugin_sdk::{
    api::v2::{ErrorCode, HostCommand, HostEvent},
    serde_json::Value,
    ui::ModalBuilder,
};

const COMPARE: &str = "photo_compare";

fn handle(event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
    let HostEvent::Window { body, .. } = event else {
        return Ok(Vec::new());
    };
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
