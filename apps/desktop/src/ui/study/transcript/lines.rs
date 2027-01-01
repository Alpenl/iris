//! Millisecond intervals in a file explicitly chosen for this window.
//! No playback attachment, model task, path or note identity is retained.
use iris_base::text::CaseInsensitiveNeedle;
use iris_media::SubtitleTrack;
use iris_plugin_host::highlights::study::SourceClock;
use std::{cell::Cell, collections::BTreeSet, ops::Range, sync::Arc};

const GAP: u32 = u32::MAX;

pub(super) struct Line {
    pub span: Range<u64>,
    pub text: Arc<str>,
}

pub(super) struct Lines {
    rows: Arc<[Line]>,
    changes: Vec<(u64, u32)>,
    selected: Option<usize>,
    cursor: Cell<usize>,
    matches: Option<Matches>,
}

/// Indexes are positions in the immutable, time-ordered source. Duplicate
/// text and overlapping cues remain distinct, including in a saved subset.
#[derive(Clone)]
pub(super) struct Matches {
    query: String,
    rows: Arc<[Line]>,
    indices: Arc<[usize]>,
}

impl Matches {
    pub fn lines(&self) -> impl ExactSizeIterator<Item = &Line> {
        self.indices.iter().map(|&i| &self.rows[i])
    }

    pub fn same_selection(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.indices, &other.indices) && Arc::ptr_eq(&self.rows, &other.rows)
    }
}

fn push_change(changes: &mut Vec<(u64, u32)>, at: u64, slot: u32) {
    if let Some(last) = changes.last_mut().filter(|(t, _)| *t == at) {
        last.1 = slot;
        if changes.len() >= 2 && changes[changes.len() - 2].1 == slot {
            changes.pop();
        }
    } else if changes.last().is_none_or(|&(_, prev)| prev != slot) {
        changes.push((at, slot));
    }
}

impl Lines {
    pub fn new(track: SubtitleTrack, duration_ms: u64) -> Option<Self> {
        let cues = track.subrip_cues()?;
        if cues.len() == 0 || cues.len() >= GAP as usize {
            return None;
        }
        let mut items = Vec::with_capacity(cues.len());
        for (source, (span, text)) in cues.enumerate() {
            items.push((
                Line {
                    span: SourceClock::subrip_interval(span, duration_ms)?,
                    text,
                },
                source,
            ));
        }
        items.sort_unstable_by_key(|(row, source)| (row.span.start, *source));
        let rows: Vec<Line> = items.into_iter().map(|(row, _)| row).collect();

        let (mut changes, mut edges, mut active) = (
            Vec::with_capacity(rows.len() * 2),
            Vec::with_capacity(rows.len() * 2),
            BTreeSet::new(),
        );
        for (idx, row) in rows.iter().enumerate() {
            edges.push((row.span.start, true, idx as u32));
            edges.push((row.span.end, false, idx as u32));
        }
        edges.sort_unstable();
        for (at, start, idx) in edges {
            if start {
                active.insert(idx);
            } else {
                active.remove(&idx);
            }
            push_change(&mut changes, at, active.last().copied().unwrap_or(GAP));
        }
        Some(Self {
            rows: rows.into(),
            changes,
            selected: None,
            cursor: Cell::new(0),
            matches: None,
        })
    }

    fn active(&self, ms: u64) -> Option<usize> {
        let idx = crate::ui::notes::cursor_index(&self.changes, &self.cursor, |&(at, _)| at <= ms)?;
        let slot = self.changes[idx].1;
        (slot != GAP).then_some(slot as usize)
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

    pub fn end_search(&mut self) {
        self.matches = None;
    }

    pub fn matches(&self, query: &str) -> Option<&Matches> {
        self.matches
            .as_ref()
            .filter(|m| m.query == query.trim() && !m.indices.is_empty())
    }

    pub fn match_position(&self) -> Option<(usize, usize)> {
        let indices = &self.matches.as_ref()?.indices;
        let index = indices.binary_search(&self.selected?).ok()?;
        Some((index + 1, indices.len()))
    }

    /// Search on an explicit action, never on a playback tick or an IME
    /// update. Begin at the current line or at the nearest side of a gap.
    pub fn find(&mut self, query: &str, ms: u64, next: bool) -> Option<(usize, usize)> {
        let query = query.trim();
        if query.is_empty() {
            self.end_search();
            return None;
        }
        let repeated = self.matches.as_ref().is_some_and(|m| m.query == query);
        if !repeated {
            let needle = CaseInsensitiveNeedle::new(query);
            let mut scratch = String::new();
            let indices = self
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, line)| {
                    needle
                        .matches_with_scratch(&line.text, &mut scratch)
                        .then_some(i)
                })
                .collect();
            self.matches = Some(Matches {
                query: query.to_owned(),
                rows: self.rows.clone(),
                indices,
            });
        }
        let hits = &self.matches(query)?.indices;
        let boundary = match self.selected.or_else(|| self.active(ms)) {
            // Include the current line in the first lookup. Repeating a
            // lookup starts on the far side of that same occurrence.
            Some(i) if next => i + usize::from(repeated),
            Some(i) => i + usize::from(!repeated),
            None => self.rows.partition_point(|line| line.span.start <= ms),
        };
        let before = hits.partition_point(|&i| i < boundary);
        let at = if next {
            before % hits.len()
        } else {
            before.checked_sub(1).unwrap_or(hits.len() - 1)
        };
        let total = hits.len();
        self.selected = Some(hits[at]);
        Some((at + 1, total))
    }

    pub fn step(&mut self, ms: u64, next: bool) -> bool {
        let target = match (self.selected.or_else(|| self.active(ms)), next) {
            (Some(i), true) => Some(i + 1),
            (Some(i), false) => i.checked_sub(1),
            (None, _) => {
                let at = self.rows.partition_point(|r| r.span.start <= ms);
                if next { Some(at) } else { at.checked_sub(1) }
            }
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
    fn search_preserves_same_time_occurrences_wraps_and_uses_the_original_text() {
        let raw = "00:00:03,000 --> 00:00:04,000\nKELVIN\n\n00:00:00,500 --> 00:00:01,000\nKelvin\n\n00:00:00,500 --> 00:00:01,500\n第二句\nkelvin";
        let mut lines = Lines::new(SubtitleTrack::parse("srt", raw).unwrap(), 4000).unwrap();
        assert_eq!(lines.find("Kelvin", 750, true), Some((2, 3)));
        assert_eq!(lines.selected().unwrap().text.as_ref(), "第二句\nkelvin");
        assert_eq!(lines.find("Kelvin", 3900, false), Some((1, 3)));
        assert_eq!(lines.find("Kelvin", 750, false), Some((3, 3)));
        assert_eq!(lines.selected().unwrap().text.as_ref(), "KELVIN");
        assert_eq!(lines.find("Kelvin", 750, true), Some((1, 3)));
        assert!(lines.matches("edited").is_none());
        let results = lines.matches("Kelvin").unwrap().clone();
        assert_eq!(lines.find("missing", 750, true), None);
        assert_eq!(lines.selected().unwrap().text.as_ref(), "Kelvin");
        assert!(lines.matches("Kelvin").is_none());
        assert_eq!(lines.find(" ", 750, true), None);
        lines.follow();
        assert_eq!(lines.find("Kelvin", 2100, true), Some((3, 3)));
        assert!(!results.same_selection(lines.matches("Kelvin").unwrap()));
        lines.end_search();
        lines.follow();
        assert_eq!(lines.find("Kelvin", 2100, false), Some((2, 3)));
        assert_eq!(lines.find("第二句", 2100, true), Some((1, 1)));
        assert_eq!(lines.find("第二句", 2100, false), Some((1, 1)));
        assert_eq!(lines.selected().unwrap().span, 500..1500);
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

    #[test]
    fn direct_interval_index_and_cursor_cache_match_subtitle_track_across_overlaps() {
        let srt = "1\n00:00:00,200 --> 00:00:00,500\nA\n\n\
                   2\n00:00:00,500 --> 00:00:00,900\nB\n\n\
                   3\n00:00:00,300 --> 00:00:00,700\nC\n\n\
                   4\n00:00:00,300 --> 00:00:00,400\nD\n\n\
                   5\n00:00:01,100 --> 00:00:01,500\nE\n";
        let track_ref = SubtitleTrack::parse("srt", srt).unwrap();
        let raw_cues: Vec<_> = track_ref.subrip_cues().unwrap().collect();
        let lines = Lines::new(SubtitleTrack::parse("srt", srt).unwrap(), 2000).unwrap();
        let check = |ms: u64| {
            let expected = track_ref
                .visible_subrip_cue(ms as i64)
                .map(|i| raw_cues[i].1.as_ref());
            assert_eq!(
                lines.displayed(ms).map(|(_, l)| l.text.as_ref()),
                expected,
                "ms={ms}"
            );
        };
        for ms in (0..=1600)
            .step_by(25)
            .chain((0..=1600).rev().step_by(33))
            .chain([399, 1100, 200, 500, 300, 1500, 0, 700, 400])
        {
            check(ms);
        }
    }

    #[test]
    #[ignore = "benchmark"]
    fn bench_transcript_deliverable_hotspots() {
        use crate::ui::study::tests::bench;
        let fmt = |ms| super::super::stamp(ms).replace('.', ",");
        let mut srt = String::with_capacity(640_000);
        for i in 0..10_000u64 {
            srt.push_str(&format!(
                "{}\n{} --> {}\n第 {i} 句课堂讲解转写内容\n\n",
                i + 1,
                fmt(i * 1000),
                fmt(i * 1000 + 850)
            ));
        }
        let mut lines = Lines::new(SubtitleTrack::parse("srt", &srt).unwrap(), 10_001_000).unwrap();
        bench("4a_10k_transcript_60k_playback_lookups", 5, || {
            lines.follow();
            (0..60_000u64)
                .filter(|tick| lines.displayed(tick * 166).is_some())
                .count()
        });
        bench("4b_10k_transcript_10k_steps", 5, || {
            lines.follow();
            std::iter::from_fn(|| lines.step(0, true).then_some(())).count()
        });
    }
}
