//! Edits that act on every caret at once.
use super::{Edit, Kind, Model, Motion, Selection, find::occurrences};
use crate::markdown;
use std::ops::Range;

const INDENT: &str = "  ";

impl Model {
    /// Type or paste over every selection. While composing, the final text
    /// replaces the composed text at every caret.
    pub fn insert(&mut self, text: &str, kind: Kind) -> bool {
        let text = self.clean(text);
        let ranges = self.targets();
        let composed = !self.marks.is_empty();
        if !composed && kind == Kind::Type && text.chars().any(char::is_whitespace) {
            self.seal();
        }
        self.marks.clear();
        let kind = if composed { Kind::Compose } else { kind };
        let done = self.replace(ranges, |_| text.clone(), kind);
        if composed {
            self.seal();
        }
        done
    }

    /// Give each caret its own line when the counts match, as copying from
    /// several carets produces.
    pub fn paste(&mut self, text: &str) -> bool {
        let text = self.clean(text);
        let lines: Vec<&str> = text.split('\n').collect();
        let ranges = self.targets();
        self.marks.clear();
        if ranges.len() > 1 && lines.len() == ranges.len() {
            return self.replace(ranges, |i| lines[i].to_owned(), Kind::Other);
        }
        self.replace(ranges, |_| text.clone(), Kind::Other)
    }

    /// Show text an input method is still composing. `selected` is relative to
    /// the new text.
    pub fn compose(&mut self, text: &str, selected: Option<Range<usize>>) -> bool {
        let text = self.clean(text);
        if self.marks.is_empty() {
            self.seal();
        }
        let ranges = self.targets();
        if !self.replace(ranges, |_| text.clone(), Kind::Compose) {
            return false;
        }
        let inner = selected.unwrap_or(text.len()..text.len());
        let ends: Vec<usize> = self.selections.iter().map(|s| s.head).collect();
        self.marks = if text.is_empty() {
            Vec::new()
        } else {
            ends.iter().map(|end| end - text.len()..*end).collect()
        };
        let clamp = |at: usize| at.min(text.len());
        let selections = ends
            .iter()
            .map(|end| {
                let start = end - text.len();
                Selection::new(start + clamp(inner.start), start + clamp(inner.end))
            })
            .collect();
        self.finish(selections, self.primary);
        true
    }

    /// Keep the composed text as it stands.
    pub fn commit(&mut self) -> bool {
        self.seal();
        !std::mem::take(&mut self.marks).is_empty()
    }

    fn targets(&self) -> Vec<Range<usize>> {
        if self.marks.is_empty() {
            self.selections.iter().map(Selection::range).collect()
        } else {
            self.marks.clone()
        }
    }

    /// Point every caret at a range given relative to the main caret, as input
    /// methods ask when they correct earlier text.
    pub fn retarget(&mut self, range: Range<usize>) {
        let base = self
            .primary_mark()
            .unwrap_or_else(|| self.primary().range());
        if base == range {
            return;
        }
        let move_by = |at: usize, from: usize, to: usize| (at + to).saturating_sub(from);
        let mut ranges: Vec<Range<usize>> = self
            .targets()
            .iter()
            .map(|r| {
                let start = self.boundary(move_by(r.start, base.start, range.start));
                let end = self.boundary(move_by(r.end, base.end, range.end));
                start.min(end)..end
            })
            .collect();
        if ranges.windows(2).any(|w| w[0].end > w[1].start) {
            ranges.truncate(1);
            ranges[0] = self.boundary(range.start)..self.boundary(range.end);
        }
        if !self.marks.is_empty() {
            self.marks = ranges.clone();
        }
        let primary = self.primary.min(ranges.len() - 1);
        self.place(
            ranges
                .iter()
                .map(|r| Selection::new(r.start, r.end))
                .collect(),
            primary,
        );
    }

    /// Replace one range per caret and leave a caret behind each.
    fn replace(
        &mut self,
        ranges: Vec<Range<usize>>,
        text: impl Fn(usize) -> String,
        kind: Kind,
    ) -> bool {
        let primary = self.primary.min(ranges.len() - 1);
        let before = self.selections.clone();
        let edits: Vec<Edit> = ranges
            .iter()
            .enumerate()
            .map(|(i, range)| Edit {
                range: range.clone(),
                text: text(i),
            })
            .collect();
        let mut delta = 0isize;
        let carets: Vec<Selection> = edits
            .iter()
            .map(|e| {
                let start = e.range.start.saturating_add_signed(delta);
                delta += e.text.len() as isize - e.range.len() as isize;
                Selection::caret(start + e.text.len())
            })
            .collect();
        let revision = self.revision;
        if !self.apply(edits, kind) {
            self.selections = before;
            return false;
        }
        if self.revision == revision {
            // Same text again. Only the carets move.
            self.place(carets, primary);
        } else {
            self.finish(carets, primary);
        }
        true
    }

    /// Delete the selection, or up to where a motion leads.
    pub fn delete(&mut self, motion: Motion) -> bool {
        self.delete_to(|model, at| model.target(at, motion))
    }

    pub fn delete_to(&mut self, target: impl Fn(&Self, usize) -> usize) -> bool {
        let mut ranges: Vec<Range<usize>> = Vec::new();
        for s in &self.selections {
            let mut range = s.range();
            if range.is_empty() {
                let to = target(self, s.head);
                range = range.start.min(to)..range.end.max(to);
            }
            match ranges.last_mut() {
                Some(last) if range.start < last.end => last.end = last.end.max(range.end),
                _ => ranges.push(range),
            }
        }
        self.replace(ranges, |_| String::new(), Kind::Delete)
    }

    /// Break the line. Lists and quotes carry on, an empty item ends the list.
    pub fn newline(&mut self) -> bool {
        self.seal();
        let mut edits: Vec<(Range<usize>, String)> = Vec::new();
        for s in &self.selections {
            let range = s.range();
            let line = self.line_range(self.line_of(range.start));
            let head = &self.text[line.start..range.start];
            let prefix = if self.kind(self.line_of(range.start)).is_code() {
                markdown::Prefix::indent(head)
            } else {
                markdown::Prefix::of(head)
            };
            let after = &self.text[range.start..line.end];
            let ends_list = s.is_empty()
                && prefix.is_item
                && prefix.len == head.len()
                && after.trim().is_empty()
                && edits.last().is_none_or(|(last, _)| last.end <= line.start);
            edits.push(if ends_list {
                (line.start..range.end, String::new())
            } else {
                (range, format!("\n{}", prefix.next))
            });
        }
        let ranges = edits.iter().map(|(range, _)| range.clone()).collect();
        let done = self.replace(ranges, |i| edits[i].1.clone(), Kind::Other);
        self.seal();
        done
    }

    /// Line blocks the carets touch, merged when they meet.
    fn blocks(&self) -> Vec<Range<usize>> {
        let mut blocks: Vec<Range<usize>> = Vec::new();
        for s in &self.selections {
            let range = s.range();
            let first = self.line_of(range.start);
            let mut last = self.line_of(range.end);
            if last > first && self.starts[last] == range.end {
                last -= 1;
            }
            match blocks.last_mut() {
                Some(block) if first <= block.end => block.end = block.end.max(last + 1),
                _ => blocks.push(first..last + 1),
            }
        }
        blocks
    }

    /// Tab: shift whole lines for selections and list items, else add spaces.
    pub fn indent(&mut self) -> bool {
        let whole = self.selections.iter().any(|s| {
            !s.is_empty() || markdown::Prefix::of(self.line(self.line_of(s.head))).is_item
        });
        if !whole {
            return self.insert(INDENT, Kind::Other);
        }
        let edits = self
            .blocks()
            .into_iter()
            .flatten()
            .filter(|line| !self.line_range(*line).is_empty())
            .map(|line| Edit {
                range: self.starts[line]..self.starts[line],
                text: INDENT.to_owned(),
            })
            .collect();
        self.apply(edits, Kind::Other)
    }

    pub fn outdent(&mut self) -> bool {
        let edits = self
            .blocks()
            .into_iter()
            .flatten()
            .filter_map(|line| {
                let text = self.line(line);
                let width = if text.starts_with('\t') {
                    1
                } else {
                    text.bytes()
                        .take(INDENT.len())
                        .take_while(|b| *b == b' ')
                        .count()
                };
                let start = self.starts[line];
                (width > 0).then(|| Edit {
                    range: start..start + width,
                    text: String::new(),
                })
            })
            .collect();
        self.apply(edits, Kind::Other)
    }

    /// Swap the touched lines with the line above or below.
    pub fn move_lines(&mut self, down: bool) -> bool {
        let blocks = self.blocks();
        let (first, last) = (blocks[0].start, blocks[blocks.len() - 1].end);
        if (down && last == self.line_count()) || (!down && first == 0) {
            return true;
        }
        let selections = self.selections.clone();
        let mut edits: Vec<Edit> = Vec::new();
        let mut moves = Vec::new();
        for block in &blocks {
            let body = self.starts[block.start]..self.line_range(block.end - 1).end;
            let other = self.line_range(if down { block.end } else { block.start - 1 });
            let shift = other.len() as isize + 1;
            moves.push((body.clone(), if down { shift } else { -shift }));
            let (body_text, other_text) = (&self.text[body.clone()], &self.text[other.clone()]);
            edits.push(if down {
                Edit {
                    range: body.start..other.end,
                    text: format!("{other_text}\n{body_text}"),
                }
            } else {
                Edit {
                    range: other.start..body.end,
                    text: format!("{body_text}\n{other_text}"),
                }
            });
        }
        // Blocks one line apart would both claim the line between them.
        if edits.windows(2).any(|w| w[0].range.end > w[1].range.start) {
            return true;
        }
        self.apply(edits, Kind::Other);
        let moved = selections
            .iter()
            .map(|s| {
                let by = moves
                    .iter()
                    .find(|(body, _)| body.start <= s.range().start && s.range().start <= body.end)
                    .map_or(0, |(_, by)| *by);
                Selection::new(
                    s.anchor.saturating_add_signed(by),
                    s.head.saturating_add_signed(by),
                )
            })
            .collect();
        self.finish(moved, self.primary);
        true
    }

    /// Copy the touched lines below themselves. Carets move to the copy.
    pub fn duplicate_lines(&mut self) -> bool {
        let selections = self.selections.clone();
        let mut edits = Vec::new();
        let mut copies = Vec::new();
        let mut added = 0;
        for block in self.blocks() {
            let body = self.starts[block.start]..self.line_range(block.end - 1).end;
            added += body.len() + 1;
            copies.push((body.clone(), added));
            edits.push(Edit {
                range: body.end..body.end,
                text: format!("\n{}", &self.text[body]),
            });
        }
        if !self.apply(edits, Kind::Other) {
            return false;
        }
        let moved = selections
            .iter()
            .map(|s| {
                let by = copies
                    .iter()
                    .find(|(body, _)| body.start <= s.range().start && s.range().start <= body.end)
                    .map_or(0, |(_, by)| *by);
                Selection::new(s.anchor + by, s.head + by)
            })
            .collect();
        self.finish(moved, self.primary);
        true
    }

    /// Whole lines including one line break, also for the last line.
    fn block_bytes(&self, block: &Range<usize>) -> Range<usize> {
        match self.starts.get(block.end) {
            Some(next) => self.starts[block.start]..*next,
            None => self.starts[block.start].saturating_sub(1)..self.text.len(),
        }
    }

    pub fn delete_lines(&mut self) -> bool {
        let ranges = self.blocks().iter().map(|b| self.block_bytes(b)).collect();
        self.replace(ranges, |_| String::new(), Kind::Other)
    }

    pub fn select_lines(&mut self) {
        let selections = self
            .blocks()
            .iter()
            .map(|block| {
                let end = self
                    .starts
                    .get(block.end)
                    .copied()
                    .unwrap_or(self.text.len());
                Selection::new(self.starts[block.start], end)
            })
            .collect();
        self.select(selections, self.primary);
    }

    pub fn select_all(&mut self) {
        self.select_one(Selection::new(0, self.text.len()));
    }

    /// Text to copy. Carets without a selection contribute nothing.
    pub fn copied(&self) -> String {
        let parts: Vec<&str> = self
            .selections
            .iter()
            .filter(|s| !s.is_empty())
            .map(|s| &self.text[s.range()])
            .collect();
        parts.join("\n")
    }

    /// Select the word under the caret, then add the next same text each time.
    pub fn select_next(&mut self) {
        if self.expand_words() {
            return;
        }
        let wanted = self.text[self.primary().range()].to_owned();
        let from = self.primary().range().end;
        let taken: Vec<Range<usize>> = self.selections.iter().map(Selection::range).collect();
        let found = self.drop_unseen(occurrences(&self.text, &wanted, true));
        let free = |range: &&Range<usize>| {
            taken
                .iter()
                .all(|t| range.end <= t.start || t.end <= range.start)
        };
        let next = found
            .iter()
            .filter(|r| r.start >= from)
            .find(free)
            .or_else(|| found.iter().find(free));
        if let Some(next) = next {
            let mut selections = self.selections.clone();
            selections.push(Selection::new(next.start, next.end));
            let primary = selections.len() - 1;
            self.select(selections, primary);
        }
    }

    pub fn select_every(&mut self) {
        self.expand_words();
        let here = self.primary().range();
        let found = self.drop_unseen(occurrences(&self.text, &self.text[here.clone()], true));
        if let Some(primary) = found.iter().position(|r| r.contains(&here.start)) {
            let selections = found
                .iter()
                .map(|r| Selection::new(r.start, r.end))
                .collect();
            self.select(selections, primary);
        }
    }

    fn expand_words(&mut self) -> bool {
        if self.selections.iter().all(|s| !s.is_empty()) {
            return false;
        }
        let selections = self
            .selections
            .iter()
            .map(|s| {
                if s.is_empty() {
                    let word = self.word_at(s.head);
                    Selection::new(word.start, word.end)
                } else {
                    *s
                }
            })
            .collect();
        self.select(selections, self.primary);
        true
    }

    /// Put a Markdown mark around every selection, or take it off again.
    pub fn toggle_wrap(&mut self, mark: &str) -> bool {
        self.expand_words();
        let around = |s: &Selection| {
            let r = s.range();
            self.text[..r.start].ends_with(mark) && self.text[r.end..].starts_with(mark)
        };
        let remove = self.selections.iter().all(around);
        let len = mark.len();
        let mut edits = Vec::new();
        let mut selections = Vec::new();
        let mut delta = 0isize;
        for s in &self.selections {
            let r = s.range();
            let (before, after, text) = if remove {
                (r.start - len..r.start, r.end..r.end + len, "")
            } else {
                (r.start..r.start, r.end..r.end, mark)
            };
            let step = if remove {
                -(len as isize)
            } else {
                len as isize
            };
            delta += step;
            selections.push(Selection::new(
                s.anchor.saturating_add_signed(delta),
                s.head.saturating_add_signed(delta),
            ));
            delta += step;
            for range in [before, after] {
                edits.push(Edit {
                    range,
                    text: text.to_owned(),
                });
            }
        }
        // Two selections may claim the same mark, as in `**a**b**`.
        if edits.windows(2).any(|w| w[0].range.end > w[1].range.start) {
            return true;
        }
        if !self.apply(edits, Kind::Other) {
            return false;
        }
        self.finish(selections, self.primary);
        true
    }
}
