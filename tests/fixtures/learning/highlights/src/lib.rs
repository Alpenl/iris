//! Request a host-owned highlight action in the invoking window. The host
//! checks live media and grants again before analysis, playback or note edits.
use iris_plugin_sdk::{
    api::v2::{ErrorCode, HostCommand, HostEvent, Id},
    serde_json::Value,
    ui::DockPanel,
};

fn handle(event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
    let HostEvent::Window {
        window,
        generation,
        body,
    } = event
    else {
        return Ok(Vec::new());
    };
    // The panel runner binds a view and media, with no seek in flight.
    if window == Id(0)
        || generation.context == Id(0)
        || generation.media == Id(0)
        || generation.seek != Id(0)
    {
        return Ok(Vec::new());
    }
    match *body {
        HostEvent::Command { id, snapshot: None }
            if matches!(
                id.as_str(),
                "next_highlight" | "play_highlights" | "note_highlight"
            ) =>
        {
            Ok(vec![DockPanel::open(id)])
        }
        _ => Ok(Vec::new()),
    }
}

iris_plugin_sdk::export_typed_plugin!(handle);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
