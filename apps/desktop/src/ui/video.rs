//! The player has already routed modal input and modified shortcuts.
pub(super) mod color;
mod decode;
mod recovery;
pub(super) use recovery::Recovery;

pub(super) use decode::{DecodeChoice, Decoding, actual};
use iris_app::{Action, VideoAction};
use iris_media::{VideoAspect, VideoLayout};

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

pub(super) fn status(layout: VideoLayout) -> Option<String> {
    if !layout.adjusted() {
        return None;
    }
    let mut label = match layout.aspect() {
        VideoAspect::Original => "原始比例",
        VideoAspect::Ratio16x9 => "16:9",
        VideoAspect::Ratio4x3 => "4:3",
        VideoAspect::Ratio21x9 => "21:9",
        VideoAspect::FillCrop => "填充裁剪",
    }
    .to_owned();
    if layout.zoom() != 1. {
        label.push_str(&format!(" · {:.0}%", layout.zoom() * 100.));
    }
    if layout.rotation() != 0 {
        label.push_str(&format!(" · {}°", layout.rotation()));
    }
    let (horizontal, vertical) = layout.mirrors();
    if horizontal {
        label.push_str(" · 水平镜像");
    }
    if vertical {
        label.push_str(" · 垂直镜像");
    }
    Some(label)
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
