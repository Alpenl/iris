//! The player has already routed modal input and modified shortcuts.
pub(super) mod color;
mod decode;
mod recovery;
pub(super) use recovery::Recovery;

use super::kit::Appearance;
pub(super) use decode::{DecodeChoice, Decoding, actual, video_ready};
use iris_app::{Action, VideoAction};
use iris_media::VideoLayout;

pub(super) fn shortcut(key: &str, shift: bool, held: bool) -> Option<Action> {
    use VideoAction::*;
    if held {
        return None;
    }
    Some(Action::Video(match (key, shift) {
        ("r", false) => RotateClockwise,
        ("r", true) => RotateCounterclockwise,
        ("h", false) => FlipHorizontal,
        ("h", true) => FlipVertical,
        ("c", false) => CycleAspect,
        _ => return None,
    }))
}

/// Changes that the aspect and rotation controls cannot show by themselves.
pub(super) fn status(layout: VideoLayout, a: Appearance) -> Option<String> {
    if !layout.adjusted() {
        return None;
    }
    let mut parts = Vec::new();
    if layout.zoom() != 1. {
        parts.push(format!("{:.0}%", layout.zoom() * 100.));
    }
    if layout.rotation() != 0 {
        parts.push(format!("{}°", layout.rotation()));
    }
    if parts.is_empty() {
        parts.push(a.label("已调整", "Adjusted").to_owned());
    }
    Some(parts.join(" · "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iris_shortcuts_are_discrete_and_leave_navigation_alone() {
        use VideoAction::*;
        for (key, shift, action) in [
            ("r", false, RotateClockwise),
            ("r", true, RotateCounterclockwise),
            ("h", false, FlipHorizontal),
            ("h", true, FlipVertical),
            ("c", false, CycleAspect),
        ] {
            assert_eq!(shortcut(key, shift, false), Some(Action::Video(action)));
            assert_eq!(shortcut(key, shift, true), None);
        }
        assert_eq!(shortcut("c", true, false), None);
        assert_eq!(shortcut("f6", false, false), None);
        assert_eq!(shortcut("tab", false, false), None);
    }
}
