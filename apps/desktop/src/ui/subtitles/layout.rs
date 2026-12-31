//! Per-load display controls. Keep text within the video stage, which
//! excludes the title, transport and seek bars in both window modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Layout {
    pub(super) follow: bool,
    pub(super) gap: u8,
    tenths: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Adjustment {
    Follow,
    Gap(i8),
    Scale(i8),
    Reset,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            follow: false,
            gap: 10,
            tenths: 10,
        }
    }
}

impl Layout {
    pub(super) fn adjust(&mut self, change: Adjustment) {
        match change {
            Adjustment::Follow => self.follow = !self.follow,
            Adjustment::Gap(step) => {
                self.follow = true;
                self.gap = self.gap.saturating_add_signed(step).min(50);
            }
            Adjustment::Scale(step) => {
                self.tenths = self.tenths.saturating_add_signed(step).clamp(5, 25);
            }
            Adjustment::Reset => *self = Self::default(),
        }
    }

    pub(super) fn scale(self) -> f32 {
        f32::from(self.tenths) / 10.
    }

    pub(super) fn spacing(self) -> f32 {
        if self.follow {
            f32::from(self.gap) / 100.
        } else {
            0.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Adjustment::*, Layout};

    #[test]
    fn spacing_and_size_are_bounded_and_reset_per_file() {
        let mut layout = Layout::default();
        assert_eq!(layout.spacing(), 0.);
        layout.adjust(Follow);
        assert_eq!(layout.spacing(), 0.1);
        layout.adjust(Gap(127));
        layout.adjust(Scale(127));
        assert_eq!(layout.spacing(), 0.5);
        assert_eq!(layout.scale(), 2.5);
        layout.adjust(Gap(-127));
        layout.adjust(Scale(-127));
        assert_eq!(layout.spacing(), 0.);
        assert!(layout.follow);
        assert_eq!(layout.scale(), 0.5);
        layout.adjust(Reset);
        assert_eq!(layout, Layout::default());
    }
}
