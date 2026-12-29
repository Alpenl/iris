//! Millisecond intervals in a file explicitly chosen for this window.
//! No playback attachment, model task, path or note identity is retained.
use iris_media::SubtitleTrack;
use iris_plugin_host::highlights::study::SourceClock;
use std::{ops::Range, sync::Arc};

pub(super) struct Line {
    pub span: Range<u64>,
    pub text: Arc<str>,
    source: usize,
}

pub(super) struct Lines {
    track: SubtitleTrack,
    rows: Vec<Line>,
    order: Vec<usize>,
    selected: Option<usize>,
}

impl Lines {
    pub fn new(track: SubtitleTrack, duration_ms: u64) -> Option<Self> {
        let cues = track.subrip_cues()?;
        let mut rows = Vec::with_capacity(cues.len());
        for (source, (span, text)) in cues.enumerate() {
            rows.push(Line {
                span: SourceClock::subrip_interval(span, duration_ms)?,
                text,
                source,
            });
        }
        if rows.is_empty() {
            return None;
        }
        // Chronological navigation includes every cue, even equal starts.
        rows.sort_unstable_by_key(|row| (row.span.start, row.source));
        let mut order = vec![0; rows.len()];
        for (index, row) in rows.iter().enumerate() {
            order[row.source] = index;
        }
        Some(Self {
            track,
            rows,
            order,
            selected: None,
        })
    }

    fn active(&self, ms: u64) -> Option<usize> {
        let source = self.track.visible_subrip_cue(ms.try_into().ok()?)?;
        self.order.get(source).copied()
    }

    pub fn displayed(&self, ms: u64) -> Option<(usize, &Line)> {
        let index = self.selected.or_else(|| self.active(ms))?;
        Some((index, &self.rows[index]))
    }

    pub fn selected(&self) -> Option<&Line> {
        self.selected.and_then(|index| self.rows.get(index))
    }

    pub fn pin(&mut self, ms: u64) -> bool {
        self.selected = self.active(ms);
        self.selected.is_some()
    }

    pub fn follow(&mut self) {
        self.selected = None;
    }

    pub fn step(&mut self, ms: u64, next: bool) -> bool {
        let current = self.selected.or_else(|| self.active(ms));
        let right = self.rows.partition_point(|row| row.span.start <= ms);
        let target = if next {
            Some(current.map_or(right, |index| index + 1))
        } else {
            current.unwrap_or(right).checked_sub(1)
        };
        let Some(index) = target.filter(|&i| i < self.rows.len()) else {
            return false;
        };
        self.selected = Some(index);
        true
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "\u{feff}1\r\n00:00:01,250 --> 00:00:01,750\r\n选中的展品\r\n\r\n2\r\n00:00:03,250 --> 00:00:03,750\r\n第三站\r\nsecond line\r\n";

    fn source() -> Lines {
        Lines::new(SubtitleTrack::parse("srt", SOURCE).unwrap(), 3750).unwrap()
    }

    #[test]
    fn follow_uses_the_original_clock_and_never_carries_a_line_through_a_gap() {
        let lines = source();
        for (position, expected) in [
            (1249, None),
            (1250, Some(0)),
            (1749, Some(0)),
            (1750, None),
            (3250, Some(1)),
            (3750, None),
            (1350, Some(0)),
            (0, None),
        ] {
            assert_eq!(lines.displayed(position).map(|(i, _)| i), expected);
        }
        assert_eq!(
            &*lines.displayed(3250).unwrap().1.text,
            "第三站\nsecond line"
        );
    }

    #[test]
    fn pinning_carries_the_selected_text_and_time_until_follow_resumes() {
        let mut lines = source();
        assert!(!lines.pin(1100));
        assert!(lines.pin(1300));
        let chosen = lines.displayed(2500).unwrap().1;
        assert_eq!(
            (chosen.span.start, chosen.text.as_ref()),
            (1250, "选中的展品")
        );
        assert!(!lines.step(3300, false));
        assert!(lines.step(3300, true));
        assert!(!lines.step(0, true));
        assert_eq!(lines.selected().unwrap().span.start, 3250);
        lines.follow();
        assert!(lines.displayed(2500).is_none());
        assert!(lines.step(2500, false));
        assert_eq!(lines.selected().unwrap().span.start, 1250);
        lines.follow();
        assert!(lines.step(2500, true));
        assert_eq!(lines.selected().unwrap().span.start, 3250);
    }

    #[test]
    fn out_of_order_and_overlapping_cues_restore_the_visible_source_text() {
        let source = "00:00:02,000 --> 00:00:03,000\nB\n\n00:00:00,500 --> 00:00:04,000\nA\n\n00:00:02,000 --> 00:00:02,500\nC";
        let lines = Lines::new(SubtitleTrack::parse("srt", source).unwrap(), 4000).unwrap();
        assert_eq!(lines.len(), 3);
        for (ms, text) in [(500, "A"), (2000, "C"), (2500, "B"), (3000, "A")] {
            assert_eq!(&*lines.displayed(ms).unwrap().1.text, text);
        }
    }

    #[test]
    fn reject_a_later_cut_instead_of_silently_shortening_or_trimming() {
        for duration in [0, 375, 3749] {
            assert!(Lines::new(SubtitleTrack::parse("srt", SOURCE).unwrap(), duration).is_none());
        }
        for (kind, source) in [
            ("txt", "plain"),
            ("vtt", "WEBVTT\n\n00:00.000 --> 00:01.000\nVTT"),
            ("lrc", "[00:00.00]LRC"),
        ] {
            let track = SubtitleTrack::parse(kind, source).unwrap();
            assert_eq!(track.visible_subrip_cue(0), None);
            assert!(Lines::new(track, 3750).is_none());
        }
    }

    #[test]
    fn never_quote_an_unmarked_preview_of_a_longer_source_sentence() {
        let line = "a".repeat(4096);
        let track = |body: &str| {
            SubtitleTrack::parse(
                "srt",
                &format!("1\n00:00:00,100 --> 00:00:01,000\n{body}\n"),
            )
            .unwrap()
        };
        let full = Lines::new(track(&line), 1000).unwrap();
        assert_eq!(full.displayed(100).unwrap().1.text.len(), 4096);
        for body in [
            format!("{line}末"),
            format!("{line}\n完整结论"),
            format!("{}末", &line[..4095]),
            format!("前文\n\n2\n00:00:00,300 --> 00:00:00,700\n{line}末"),
        ] {
            // Playback still has its bounded display preview.
            let preview = track(&body);
            assert_eq!(preview.visible_subrip_cue(100), None);
            assert!(Lines::new(preview, 1000).is_none());
        }
    }
}
