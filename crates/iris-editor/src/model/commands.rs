//! Edits that act on every caret at once.
use super::{Edit, Kind, Model, Motion, Selection, Step, find::occurrences};
use crate::markdown;
use std::ops::Range;

const INDENT: &str = "  ";

impl Model {
    pub fn insert(&mut self, text: &str, kind: Kind) -> bool {
        let text = self.clean(text);
        // GPUI's Windows IME reports an empty string without a replacement
        // range for a cancelled composition, sometimes before any preedit.
        if kind == Kind::Type && text.is_empty() {
            return self.cancel_composition();
        }
        let (ranges, composed) = (self.targets(), !self.marks.is_empty());
        let prev_sealed = self.sealed;
        if !composed && kind == Kind::Type && text.chars().any(char::is_whitespace) {
            self.sealed = true;
        }
        let k = if composed { Kind::Compose } else { kind };
        if !self.replace_ranges(&ranges, self.primary, |_| text.clone(), k) {
            self.sealed = prev_sealed;
            return false;
        }
        if composed {
            self.commit();
        }
        true
    }

    pub fn paste(&mut self, text: &str) -> bool {
        let text = self.clean(text);
        let (lines, ranges) = (text.split('\n').collect::<Vec<_>>(), self.targets());
        let split = ranges.len() > 1 && lines.len() == ranges.len();
        let f = |i: usize| {
            if split {
                lines[i].to_owned()
            } else {
                text.clone()
            }
        };
        let ok = self.replace_ranges(&ranges, self.primary, f, Kind::Other);
        if ok && !self.marks.is_empty() {
            self.commit();
        }
        ok
    }

    pub fn compose(&mut self, text: &str, selected: Option<Range<usize>>) -> bool {
        let (text, selected) = self.clean_with_utf16(text, selected);
        if text.is_empty() {
            return self.cancel_composition();
        }
        let prev_sealed = self.sealed;
        let first = self.marks.is_empty();
        if first {
            // Reserve one reversible step even when the first candidate is
            // identical to the selection. Until commit, this step cannot
            // discard existing redo entries or evict older undo history.
            self.undo.push_back(Step {
                batches: Vec::new(),
                before: (self.selections.clone(), self.primary),
                after: (Vec::new(), 0),
                kind: Kind::Compose,
                bytes: 0,
            });
            self.sealed = false;
        }
        let (ranges, inner) = (self.targets(), selected.unwrap_or(text.len()..text.len()));
        let (edits, ends) = build_edits(&ranges, |_| text.clone());
        let starts: Vec<_> = ends.iter().map(|&e| e.saturating_sub(text.len())).collect();
        let (lo, hi) = (inner.start.min(text.len()), inner.end.min(text.len()));
        let sels = starts
            .iter()
            .map(|&s| Selection::new(s + lo, s + hi))
            .collect();
        if !self.apply(
            edits,
            Some((sels, self.primary.min(ranges.len() - 1))),
            Kind::Compose,
        ) {
            if first {
                self.undo.pop_back();
            }
            self.sealed = prev_sealed;
            return false;
        }
        self.marks = starts.into_iter().zip(ends).map(|(s, e)| s..e).collect();
        true
    }

    fn cancel_composition(&mut self) -> bool {
        if !self.marks.is_empty() {
            self.marks.clear();
            let step = self.undo.pop_back().expect("marked input owns one step");
            debug_assert_eq!(step.kind, Kind::Compose);
            self.replay(&step, true);
        }
        true
    }

    pub fn commit(&mut self) -> bool {
        self.sealed = true;
        if self.marks.is_empty() {
            return false;
        }
        self.marks.clear();
        let step = self.undo.back_mut().expect("marked input owns one step");
        debug_assert_eq!(step.kind, Kind::Compose);
        if step.batches.is_empty() {
            self.undo.pop_back();
        } else {
            step.after = (self.selections.clone(), self.primary);
            self.record_edit();
        }
        true
    }
    fn targets(&self) -> Vec<Range<usize>> {
        if self.marks.is_empty() {
            self.selections.iter().map(Selection::range).collect()
        } else {
            self.marks.clone()
        }
    }
    pub fn delete_selected(&mut self) -> bool {
        let r: Vec<_> = self.selections.iter().map(Selection::range).collect();
        self.replace_ranges(&r, self.primary, |_| String::new(), Kind::Delete)
    }
    pub fn delete(&mut self, motion: Motion) -> bool {
        self.delete_to(|m, at| m.target(at, motion))
    }
    pub fn select_all(&mut self) {
        self.select_one(Selection::new(0, self.text.len()));
    }

    pub fn retarget(&mut self, range: Range<usize>) {
        let (rs, re) = (self.boundary(range.start), self.boundary(range.end));
        let range = rs.min(re)..rs.max(re);
        let base = self
            .primary_mark()
            .unwrap_or_else(|| self.primary().range());
        if base == range {
            return;
        }
        let sh = |at: usize, f, t| self.boundary(at.saturating_add(t).saturating_sub(f));
        let mut ranges: Vec<_> = self
            .targets()
            .into_iter()
            .map(|r| {
                let (s, e) = (
                    sh(r.start, base.start, range.start),
                    sh(r.end, base.end, range.end),
                );
                s.min(e)..e
            })
            .collect();
        let mixed =
            !self.marks.is_empty() && ranges.iter().any(Range::is_empty) != range.is_empty();
        let clash = |w: &[Range<usize>]| {
            w[0].end > w[1].start
                || (w[0].end == w[1].start && (w[0].is_empty() || w[1].is_empty()))
        };
        if mixed || ranges.windows(2).any(clash) {
            ranges = vec![range];
        }
        let keep = !self.marks.is_empty() && !ranges.iter().all(Range::is_empty);
        if keep {
            self.marks = ranges.clone();
        } else if !self.marks.is_empty() {
            self.commit();
        }
        let p = self.primary.min(ranges.len() - 1);
        self.place(ranges.into_iter().map(Selection::from_range).collect(), p);
    }

    fn replace_ranges(
        &mut self,
        ranges: &[Range<usize>],
        primary: usize,
        text: impl Fn(usize) -> String,
        kind: Kind,
    ) -> bool {
        let (edits, ends) = build_edits(ranges, text);
        let sels = ends.into_iter().map(Selection::caret).collect();
        self.apply(edits, Some((sels, primary.min(ranges.len() - 1))), kind)
    }

    pub fn delete_to(&mut self, target: impl Fn(&Self, usize) -> usize) -> bool {
        let mut raw: Vec<_> = self
            .selections
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let r = s.range();
                let r = if r.is_empty() {
                    let to = target(self, s.head);
                    r.start.min(to)..r.end.max(to)
                } else {
                    r
                };
                (r, i == self.primary)
            })
            .collect();
        raw.sort_by_key(|(r, _)| (r.start, r.end));
        let mut merged: Vec<(Range<usize>, bool)> = Vec::with_capacity(raw.len());
        for (r, main) in raw {
            match merged.last_mut() {
                Some((last, lm)) if r.start <= last.end => {
                    (last.end, *lm) = (last.end.max(r.end), *lm || main)
                }
                _ => merged.push((r, main)),
            }
        }
        let primary = merged.iter().position(|(_, m)| *m).unwrap_or(0);
        let ranges: Vec<_> = merged.into_iter().map(|(r, _)| r).collect();
        self.replace_ranges(&ranges, primary, |_| String::new(), Kind::Delete)
    }

    pub fn newline(&mut self) -> bool {
        self.sealed = true;
        let mut edits: Vec<Edit> = Vec::new();
        for s in &self.selections {
            let range = s.range();
            let ix = self.line_of(range.start);
            let line = self.line_range(ix);
            let head = &self.text[line.start..range.start];
            let p = markdown::Prefix::of(head, self.kinds[ix].is_code());
            let ends_list = s.is_empty()
                && p.is_item
                && p.len == head.len()
                && self.text[range.start..line.end].trim().is_empty()
                && edits.last().is_none_or(|(last, _)| last.end <= line.start);
            edits.push(if ends_list {
                (line.start..range.end, String::new())
            } else {
                (range, format!("\n{}", p.next))
            });
        }
        let ranges: Vec<_> = edits.iter().map(|(r, _)| r.clone()).collect();
        let done = self.replace_ranges(&ranges, self.primary, |i| edits[i].1.clone(), Kind::Other);
        self.sealed = true;
        done
    }

    fn blocks(&self, expand_folds: bool) -> Vec<Range<usize>> {
        let mut blocks: Vec<Range<usize>> = Vec::new();
        for s in &self.selections {
            let r = s.range();
            let (first, mut last) = (self.line_of(r.start), self.line_of(r.end));
            if last > first && self.starts[last] == r.end {
                last -= 1;
            }
            let b = if expand_folds {
                self.expand_folded(first..last + 1)
            } else {
                first..last + 1
            };
            match blocks.last_mut() {
                Some(prev) if b.start <= prev.end => prev.end = prev.end.max(b.end),
                _ => blocks.push(b),
            }
        }
        blocks
    }

    fn expand_folded(&self, block: Range<usize>) -> Range<usize> {
        let last = block.end - 1;
        let end = match self.next_line(last) {
            Some(n) => block.end.max(n),
            None if self.is_folded(last) => self.line_count(),
            None => block.end,
        };
        block.start..end
    }

    pub fn indent(&mut self) -> bool {
        let item = |s: &Selection| {
            !s.is_empty() || markdown::Prefix::item_len(self.line(self.line_of(s.head))).is_some()
        };
        if !self.selections.iter().any(item) {
            return self.insert(INDENT, Kind::Other);
        }
        let mut edits = Vec::new();
        for l in self.blocks(false).into_iter().flatten() {
            if !self.line_range(l).is_empty() {
                edits.push((self.starts[l]..self.starts[l], INDENT.to_owned()));
            }
        }
        self.apply(edits, None, Kind::Other)
    }

    pub fn outdent(&mut self) -> bool {
        let mut edits = Vec::new();
        for l in self.blocks(false).into_iter().flatten() {
            let t = self.line(l);
            let w = if t.starts_with('\t') {
                1
            } else {
                t.bytes()
                    .take(INDENT.len())
                    .take_while(|&b| b == b' ')
                    .count()
            };
            if w > 0 {
                edits.push((self.starts[l]..self.starts[l] + w, String::new()));
            }
        }
        self.apply(edits, None, Kind::Other)
    }

    pub fn move_lines(&mut self, down: bool) -> bool {
        let blocks = self.blocks(true);
        if (down && blocks.last().unwrap().end >= self.line_count())
            || (!down && blocks[0].start == 0)
        {
            return true;
        }
        let (mut edits, mut shifts) = (Vec::new(), Vec::new());
        for b in &blocks {
            let ol = if down {
                self.expand_folded(b.end..b.end + 1)
            } else {
                self.previous_line(b.start).unwrap_or(0)..b.start
            };
            let (body, other) = (self.line_span(b.clone()), self.line_span(ol));
            let (a, b) = if down { (body, other) } else { (other, body) };
            shifts.push((a.clone(), b.len() as isize + 1));
            shifts.push((b.clone(), -(a.len() as isize + 1)));
            edits.push((
                a.start..b.end,
                format!("{}\n{}", &self.text[b], &self.text[a]),
            ));
        }
        if edits.windows(2).any(|w| w[0].0.end > w[1].0.start) {
            return true;
        }
        let saved_folds: Vec<_> = self.folds.iter().map(|&at| shift_in(&shifts, at)).collect();
        let limit = self.text.len();
        let moved = self
            .selections
            .iter()
            .map(|s| {
                let delta = shift_by(&shifts, s.range().start);
                Selection::new(
                    s.anchor.saturating_add_signed(delta).min(limit),
                    s.head.saturating_add_signed(delta).min(limit),
                )
            })
            .collect();
        let ok = self.apply(edits, Some((moved, self.primary)), Kind::Other);
        if ok && !saved_folds.is_empty() {
            self.folds = saved_folds;
            self.refold();
            self.reveal_carets();
        }
        ok
    }

    pub fn duplicate_lines(&mut self) -> bool {
        let (mut edits, mut shifts, mut added) = (Vec::new(), Vec::new(), 0isize);
        for b in self.blocks(false) {
            let body = self.line_span(b);
            added += body.len() as isize + 1;
            shifts.push((body.clone(), added));
            edits.push((body.end..body.end, format!("\n{}", &self.text[body])));
        }
        let moved = self
            .selections
            .iter()
            .map(|s| s.shift(shift_by(&shifts, s.range().start)))
            .collect();
        self.apply(edits, Some((moved, self.primary)), Kind::Other)
    }

    pub fn delete_lines(&mut self) -> bool {
        let ranges: Vec<_> = self
            .blocks(false)
            .into_iter()
            .map(|b| match self.starts.get(b.end) {
                Some(&next) => self.starts[b.start]..next,
                None => self.starts[b.start].saturating_sub(1)..self.text.len(),
            })
            .collect();
        self.replace_ranges(&ranges, self.primary, |_| String::new(), Kind::Other)
    }

    pub fn select_lines(&mut self) {
        let blocks = self.blocks(false);
        let pl = self.line_of(self.primary().range().start);
        let primary = blocks.iter().position(|b| b.contains(&pl)).unwrap_or(0);
        let end_of = |b: &Range<usize>| self.starts.get(b.end).copied().unwrap_or(self.text.len());
        let sels = blocks
            .iter()
            .map(|b| Selection::new(self.starts[b.start], end_of(b)))
            .collect();
        self.select(sels, primary);
    }

    pub fn copy_text(&self) -> Option<String> {
        let parts: Vec<_> = self
            .selections
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| &self.text[s.range()])
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
        self.multiline.then(|| {
            self.blocks(false)
                .into_iter()
                .map(|b| format!("{}\n", &self.text[self.line_span(b)]))
                .collect()
        })
    }

    pub fn select_next(&mut self) {
        if self.expand_words() {
            return;
        }
        let wanted = self.text[self.primary().range()].to_owned();
        if wanted.is_empty() {
            return;
        }
        let from = self.primary().range().end;
        let taken: Vec<_> = self.selections.iter().map(Selection::range).collect();
        let found = self.drop_unseen(occurrences(&self.text, &wanted, true));
        let free = |r: &&Range<usize>| taken.iter().all(|t| r.end <= t.start || t.end <= r.start);
        if let Some(next) = found
            .iter()
            .filter(|r| r.start >= from)
            .find(free)
            .or_else(|| found.iter().find(free))
        {
            let mut sels = self.selections.clone();
            sels.push(Selection::from_range(next.clone()));
            let p = sels.len() - 1;
            self.select(sels, p);
        }
    }

    pub fn select_every(&mut self) {
        self.expand_words();
        let here = self.primary().range();
        let found = self.drop_unseen(occurrences(&self.text, &self.text[here.clone()], true));
        if let Some(p) = found.iter().position(|r| r.contains(&here.start)) {
            self.select(found.into_iter().map(Selection::from_range).collect(), p);
        }
    }

    fn expand_words(&mut self) -> bool {
        let (mut grew, mut sels) = (false, Vec::with_capacity(self.selections.len()));
        for &s in &self.selections {
            if !s.is_empty() {
                sels.push(s);
            } else {
                let w = self.word_at(s.head);
                grew |= !w.is_empty();
                sels.push(Selection::from_range(w));
            }
        }
        if grew {
            self.select(sels, self.primary);
        }
        grew
    }

    pub fn toggle_wrap(&mut self, mark: &str) -> bool {
        self.expand_words();
        let remove = self.selections.iter().all(|s| {
            let r = s.range();
            self.text[..r.start].ends_with(mark) && self.text[r.end..].starts_with(mark)
        });
        let len = mark.len();
        let step = if remove {
            -(len as isize)
        } else {
            len as isize
        };
        let (mut edits, mut sels, mut delta) = (Vec::new(), Vec::new(), 0isize);
        for s in &self.selections {
            let r = s.range();
            let (a, b, t) = if remove {
                (r.start - len..r.start, r.end..r.end + len, "")
            } else {
                (r.start..r.start, r.end..r.end, mark)
            };
            delta += step;
            sels.push(s.shift(delta));
            delta += step;
            edits.push((a, t.to_owned()));
            edits.push((b, t.to_owned()));
        }
        if edits.windows(2).any(|w| w[0].0.end > w[1].0.start) {
            return true;
        }
        self.apply(edits, Some((sels, self.primary)), Kind::Other)
    }
}

fn build_edits(ranges: &[Range<usize>], text: impl Fn(usize) -> String) -> (Vec<Edit>, Vec<usize>) {
    let n = ranges.len();
    let (mut d, mut edits, mut ends) = (0isize, Vec::with_capacity(n), Vec::with_capacity(n));
    for (i, r) in ranges.iter().enumerate() {
        let new = text(i);
        let start = r.start.saturating_add_signed(d);
        d += new.len() as isize - r.len() as isize;
        ends.push(start + new.len());
        edits.push((r.clone(), new));
    }
    (edits, ends)
}

fn shift_by(shifts: &[(Range<usize>, isize)], at: usize) -> isize {
    shifts
        .iter()
        .find(|(r, _)| r.start <= at && at <= r.end)
        .map_or(0, |(_, by)| *by)
}
fn shift_in(shifts: &[(Range<usize>, isize)], at: usize) -> usize {
    at.saturating_add_signed(shift_by(shifts, at))
}
