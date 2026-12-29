use super::{Appearance, VideoAdjustments};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum Axis {
    Brightness,
    Contrast,
    Saturation,
    Gamma,
}

impl Axis {
    pub(super) const ALL: [Self; 4] = [
        Self::Brightness,
        Self::Contrast,
        Self::Saturation,
        Self::Gamma,
    ];

    pub(in crate::ui) fn value(self, values: VideoAdjustments) -> i8 {
        match self {
            Self::Brightness => values.brightness,
            Self::Contrast => values.contrast,
            Self::Saturation => values.saturation,
            Self::Gamma => values.gamma,
        }
    }

    pub(super) fn replace(self, mut values: VideoAdjustments, next: i8) -> VideoAdjustments {
        match self {
            Self::Brightness => values.brightness = next,
            Self::Contrast => values.contrast = next,
            Self::Saturation => values.saturation = next,
            Self::Gamma => values.gamma = next,
        }
        values
    }

    pub(in crate::ui) fn numeric(value: f64) -> Option<i8> {
        (-100.0..=100.0)
            .contains(&value)
            .then(|| value.round() as i8)
    }

    pub(in crate::ui) fn position(progress: f32) -> Option<i8> {
        Self::numeric(f64::from(progress) * 200. - 100.)
    }

    pub(in crate::ui) fn key(key: &str, current: i8, shift: bool) -> Option<i8> {
        let step = if shift { 10 } else { 1 };
        Some(match key {
            "left" => current.saturating_sub(step).max(-100),
            "right" => current.saturating_add(step).min(100),
            "home" => -100,
            "end" => 100,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(in crate::ui) enum Choice {
    Slider(Axis),
    Undo,
    Redo,
    Reset,
}

impl Choice {
    pub(in crate::ui) const ALL: [Self; 7] = [
        Self::Slider(Axis::Brightness),
        Self::Slider(Axis::Contrast),
        Self::Slider(Axis::Saturation),
        Self::Slider(Axis::Gamma),
        Self::Undo,
        Self::Redo,
        Self::Reset,
    ];

    pub(in crate::ui) fn id(self) -> &'static str {
        match self {
            Self::Slider(Axis::Brightness) => "video-brightness",
            Self::Slider(Axis::Contrast) => "video-contrast",
            Self::Slider(Axis::Saturation) => "video-saturation",
            Self::Slider(Axis::Gamma) => "video-gamma",
            Self::Undo => "video-color-undo",
            Self::Redo => "video-color-redo",
            Self::Reset => "video-color-reset",
        }
    }

    pub(in crate::ui) fn name(self, a: Appearance) -> &'static str {
        let (zh, en) = self.names();
        a.label(zh, en)
    }

    pub(in crate::ui) fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Slider(Axis::Brightness) => ("亮度", "Brightness"),
            Self::Slider(Axis::Contrast) => ("对比度", "Contrast"),
            Self::Slider(Axis::Saturation) => ("饱和度", "Saturation"),
            Self::Slider(Axis::Gamma) => ("伽马", "Gamma"),
            Self::Undo => ("撤销调整", "Undo adjustment"),
            Self::Redo => ("重做调整", "Redo adjustment"),
            Self::Reset => ("恢复默认色彩", "Reset colors"),
        }
    }
}
