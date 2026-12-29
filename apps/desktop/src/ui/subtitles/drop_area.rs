//! Only a subtitle-only gesture targets a slot. Mixed batches retain their
//! original ordering and go through the normal file-opening path.
use iris_app::{OpenIntent, SubtitleSlot, file_intent};
use std::path::{Path, PathBuf};

pub(super) fn first(paths: &[PathBuf]) -> Option<&Path> {
    let path = paths.first()?;
    paths
        .iter()
        .all(|path| matches!(file_intent(path), OpenIntent::Subtitle { .. }))
        .then_some(path.as_path())
}

#[derive(Clone, Copy)]
pub(super) struct Area {
    pub(super) viewport: [f32; 2],
    pub(super) origin: [f32; 2],
    pub(super) size: [f32; 2],
}

impl Area {
    pub(super) fn slot(self, viewport: [f32; 2], [x, y]: [f32; 2]) -> Option<SubtitleSlot> {
        let [left, top] = self.origin;
        let [width, height] = self.size;
        if self.viewport != viewport
            || ![width, height, viewport[0], viewport[1]]
                .into_iter()
                .all(|n| n.is_finite() && n > 0.)
            || !(0. ..viewport[0]).contains(&x)
            || !(0. ..viewport[1]).contains(&y)
            || !(left..left + width).contains(&x)
            || !(top..top + height).contains(&y)
        {
            return None;
        }
        Some(if y < top + height / 2. {
            SubtitleSlot::Secondary
        } else {
            SubtitleSlot::Primary
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SubtitleSlot::{Primary, Secondary};

    const STAGE: Area = Area {
        viewport: [900., 700.],
        origin: [240., 70.],
        size: [660., 480.],
    };

    #[test]
    fn each_drop_uses_the_playing_stage_midline_even_when_chrome_is_asymmetric() {
        let slot = |y| STAGE.slot(STAGE.viewport, [450., y]);
        assert_eq!(slot(70.), Some(Secondary));
        assert_eq!(slot(309.9), Some(Secondary));
        assert_eq!(slot(310.), Some(Primary));
        assert_eq!(slot(320.), Some(Primary));
        assert_eq!(slot(549.9), Some(Primary));
        let full = Area {
            origin: [0.; 2],
            size: STAGE.viewport,
            ..STAGE
        };
        assert_eq!(full.slot(full.viewport, [0., 349.]), Some(Secondary));
        assert_eq!(full.slot(full.viewport, [0., 350.]), Some(Primary));
    }

    #[test]
    fn chrome_sidebar_missing_or_stale_geometry_never_replace_a_track() {
        for point in [
            [450., 35.],
            [450., 550.],
            [450., 620.],
            [200., 80.],
            [900., 150.],
            [f32::NAN, 150.],
            [240., f32::INFINITY],
        ] {
            assert_eq!(STAGE.slot(STAGE.viewport, point), None);
        }
        assert_eq!(STAGE.slot([900., 710.], [450., 120.]), None);
        for size in [[0., 480.], [660., 0.], [660., f32::INFINITY]] {
            assert_eq!(
                (Area { size, ..STAGE }).slot(STAGE.viewport, [450., 120.]),
                None
            );
        }
    }

    #[test]
    fn only_first_subtitle_in_a_pure_drop_is_attached_to_the_selected_half() {
        let pair = ["words.LrC", "translation.VTT"].map(PathBuf::from);
        assert_eq!(first(&pair), Some(pair[0].as_path()));
        assert_eq!(first(&pair[1..]), Some(pair[1].as_path()));
        assert_eq!(first(&[]), None);
        for other in ["movie.mkv", "notes.txt", "song.flac", "folder"] {
            for files in [[other, "words.srt"], ["words.srt", other]] {
                assert_eq!(first(&files.map(PathBuf::from)), None);
            }
        }
    }
}
