//! Time positions are scoped to the current media, including same-media seeks.
use iris_plugin_sdk::{
    api::{
        Widget,
        content::{TextAction, TextBlock, TextContent, TextSpan},
        v2::{Generation, HostEvent},
    },
    serde_json::Value,
    ui,
};

/// The editor outlives the collection mount. A seek keeps the same draft,
/// while a media or context change must never adopt an earlier submission.
pub fn draft_key(generation: Generation, target: &str) -> String {
    format!("c{}-m{}-{target}", generation.context.0, generation.media.0)
}

pub fn position(event: &HostEvent<Value>) -> Option<f64> {
    match event {
        HostEvent::WindowOpened { snapshot: Some(s) }
        | HostEvent::Command {
            snapshot: Some(s), ..
        }
        | HostEvent::Action {
            snapshot: Some(s), ..
        }
        | HostEvent::MediaOpened { snapshot: s, .. }
        | HostEvent::StateChanged { snapshot: s, .. } => s.media.map(|_| s.position),
        HostEvent::Tick { position, .. } | HostEvent::Seeked { position, .. } => Some(*position),
        _ => None,
    }
    .filter(|p| p.is_finite() && *p >= 0.0)
}

pub fn timestamp(seconds: f64, label: &str) -> Widget {
    let time = seconds as u64;
    let mut stamp = TextSpan::new(format!("{:02}:{:02}", time / 60, time % 60));
    stamp.action = Some(TextAction::Seek { seconds });
    stamp.style.accent = true;
    ui::rich_text(
        "timestamp",
        TextContent::Blocks {
            blocks: vec![TextBlock {
                spans: vec![stamp, TextSpan::new(format!("  {label}"))],
                ..TextBlock::default()
            }],
        },
    )
}
