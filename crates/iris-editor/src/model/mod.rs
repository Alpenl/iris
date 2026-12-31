//! Text, carets, undo and folds. Nothing here touches the window.
mod commands;
mod find;
mod motion;
#[cfg(test)]
mod tests;

use crate::markdown::{self, Atom, LineKind};
use std::{collections::VecDeque, ops::Range, rc::Rc};

pub use find::Find;
pub(crate) use motion::Motion;

/// Whether links to a target are drawn as their label only.
pub type Conceal = Rc<dyn Fn(&str) -> bool>;

const UNDO_BYTES: usize = 8 * 1024 * 1024;

/// One caret. `anchor` stays put while `head` moves. Both are byte offsets.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
    /// Horizontal position kept while moving through shorter rows.
    pub(crate) goal: Option<f32>,
}

impl Selection {
    pub fn new(anchor: usize, head: usize) -> Self {
        Self {
            anchor,
            head,
            goal: None,
        }
    }

    pub fn caret(at: usize) -> Self {
        Self::new(at, at)
    }

    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

/// Neighboring edits of the same kind share one undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Type,
    Delete,
    Compose,
    Other,
}

/// `old` was replaced by `new` at `at`, an offset in the text after the batch.
struct Change {
    at: usize,
    old: String,
    new: String,
}

struct Step {
    batches: Vec<Vec<Change>>,
    before: (Vec<Selection>, usize),
    after: (Vec<Selection>, usize),
    kind: Kind,
    bytes: usize,
}

pub(crate) struct Model {
    text: String,
    /// Offset of the first byte of every line.
    starts: Vec<usize>,
    kinds: Vec<LineKind>,
    selections: Vec<Selection>,
    primary: usize,
    /// Text an input method is still composing, one range per caret.
    marks: Vec<Range<usize>>,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    sealed: bool,
    /// Offsets of the folded headings.
    folds: Vec<usize>,
    /// Hidden lines, sorted and disjoint.
    hidden: Vec<Range<usize>>,
    pub find: Find,
    pub revision: u64,
    pub limit: usize,
    pub multiline: bool,
    pub conceal: Option<Conceal>,
}

impl Model {
    pub fn new(multiline: bool) -> Self {
        Self {
            text: String::new(),
            starts: vec![0],
            kinds: vec![LineKind::Text],
            selections: vec![Selection::caret(0)],
            primary: 0,
            marks: Vec::new(),
            undo: VecDeque::new(),
            redo: Vec::new(),
            sealed: true,
            folds: Vec::new(),
            hidden: Vec::new(),
            find: Find::default(),
            revision: 0,
            limit: usize::MAX,
            multiline,
            conceal: None,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// Load another document. Undo never crosses this point.
    pub fn load(&mut self, text: &str) {
        let find = std::mem::take(&mut self.find);
        let conceal = self.conceal.take();
        let revision = self.revision + 1;
        *self = Self {
            limit: self.limit,
            find,
            revision,
            conceal,
            ..Self::new(self.multiline)
        };
        self.text = self.clean(text);
        self.reindex();
    }

    /// Normalize line ends and drop characters no text file should hold.
    pub fn clean(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            let c = if c == '\r' {
                if chars.peek() == Some(&'\n') {
                    continue;
                }
                '\n'
            } else {
                c
            };
            match c {
                '\n' if !self.multiline => out.push(' '),
                '\n' | '\t' => out.push(c),
                c if c.is_control() => {}
                c => out.push(c),
            }
        }
        out
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|start| *start <= at) - 1
    }

    /// Bytes of a line, without its line break.
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let end = self
            .starts
            .get(line + 1)
            .map_or(self.text.len(), |next| next - 1);
        self.starts[line]..end
    }

    pub fn line(&self, line: usize) -> &str {
        &self.text[self.line_range(line)]
    }

    pub fn kind(&self, line: usize) -> LineKind {
        self.kinds[line]
    }

    /// Concealed links of a line, in offsets of the whole text.
    pub fn atoms(&self, line: usize) -> Vec<Atom> {
        let Some(conceal) = &self.conceal else {
            return Vec::new();
        };
        if self.kind(line).is_code() {
            return Vec::new();
        }
        let start = self.line_range(line).start;
        let shift = |r: Range<usize>| r.start + start..r.end + start;
        markdown::atoms(self.line(line), &**conceal)
            .into_iter()
            .map(|atom| Atom {
                range: shift(atom.range),
                hidden: shift(atom.hidden),
                ..atom
            })
            .collect()
    }

    /// The concealed link that an offset lies strictly inside of.
    pub fn atom_around(&self, at: usize) -> Option<Range<usize>> {
        self.atoms(self.line_of(at))
            .into_iter()
            .map(|atom| atom.range)
            .find(|range| range.start < at && at < range.end)
    }

    /// Text nobody can see is never found or replaced.
    pub(super) fn drop_unseen(&self, mut found: Vec<Range<usize>>) -> Vec<Range<usize>> {
        if self.conceal.is_some() {
            found.retain(|range| {
                self.atoms(self.line_of(range.start))
                    .iter()
                    .all(|atom| range.end <= atom.hidden.start || atom.hidden.end <= range.start)
            });
        }
        found
    }

    pub fn selections(&self) -> &[Selection] {
        &self.selections
    }

    pub fn primary(&self) -> Selection {
        self.selections[self.primary]
    }

    pub fn marks(&self) -> &[Range<usize>] {
        &self.marks
    }

    /// The composed range that belongs to the main caret.
    pub fn primary_mark(&self) -> Option<Range<usize>> {
        let head = self.primary().head;
        self.marks
            .iter()
            .find(|mark| mark.start <= head && head <= mark.end)
            .or(self.marks.first())
            .cloned()
    }

    /// Any deliberate caret move ends the current undo step and composition.
    pub fn select(&mut self, selections: Vec<Selection>, primary: usize) {
        self.marks.clear();
        self.place(selections, primary);
        self.sealed = true;
        self.reveal_carets();
    }

    pub fn select_one(&mut self, selection: Selection) {
        self.select(vec![selection], 0);
    }

    /// Clamp, sort and merge carets. The main one survives a merge.
    fn place(&mut self, selections: Vec<Selection>, primary: usize) {
        let mut all: Vec<(Selection, bool)> = selections
            .into_iter()
            .enumerate()
            .map(|(i, mut s)| {
                s.anchor = self.boundary(s.anchor);
                s.head = self.boundary(s.head);
                (s, i == primary)
            })
            .collect();
        all.sort_by_key(|(s, _)| (s.range().start, s.range().end));
        let mut merged: Vec<(Selection, bool)> = Vec::with_capacity(all.len());
        for (next, main) in all {
            if let Some((last, last_main)) = merged.last_mut() {
                let (a, b) = (last.range(), next.range());
                let touch = b.start < a.end || (b.start == a.end && (a.is_empty() || b.is_empty()));
                if touch {
                    let (start, end) = (a.start, a.end.max(b.end));
                    let lead = if main { next } else { *last };
                    let reversed = lead.head < lead.anchor;
                    let goal = lead.goal;
                    *last = if reversed {
                        Selection::new(end, start)
                    } else {
                        Selection::new(start, end)
                    };
                    last.goal = goal;
                    *last_main |= main;
                    continue;
                }
            }
            merged.push((next, main));
        }
        if merged.is_empty() {
            merged.push((Selection::caret(0), true));
        }
        self.primary = merged.iter().position(|(_, main)| *main).unwrap_or(0);
        self.selections = merged.into_iter().map(|(s, _)| s).collect();
    }

    fn boundary(&self, at: usize) -> usize {
        let mut at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    fn reindex(&mut self) {
        self.starts.clear();
        self.starts.push(0);
        self.starts.extend(
            self.text
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        );
        self.kinds = markdown::line_kinds(&self.text);
        self.refold();
        self.search();
        self.revision += 1;
    }

    /// Apply sorted, disjoint edits. Carets move with the text around them.
    /// Nothing changes when the result would exceed the size limit.
    pub(crate) fn apply(&mut self, edits: Vec<Edit>, kind: Kind) -> bool {
        debug_assert!(edits.windows(2).all(|w| w[0].range.end <= w[1].range.start));
        let edits: Vec<Edit> = edits
            .into_iter()
            .filter(|e| self.text[e.range.clone()] != e.text)
            .collect();
        if edits.is_empty() {
            return true;
        }
        let removed: usize = edits.iter().map(|e| e.range.len()).sum();
        let added: usize = edits.iter().map(|e| e.text.len()).sum();
        if self.text.len() - removed + added > self.limit {
            return false;
        }
        self.marks.clear();
        let before = (self.selections.clone(), self.primary);
        let selections = self
            .selections
            .iter()
            .map(|s| Selection::new(shift(&edits, s.anchor), shift(&edits, s.head)))
            .collect();
        self.folds = self.folds.iter().map(|at| shift(&edits, *at)).collect();

        let mut text = String::with_capacity(self.text.len() + added - removed);
        let mut batch = Vec::with_capacity(edits.len());
        let mut from = 0;
        for edit in edits {
            text.push_str(&self.text[from..edit.range.start]);
            batch.push(Change {
                at: text.len(),
                old: self.text[edit.range.clone()].to_owned(),
                new: edit.text.clone(),
            });
            text.push_str(&edit.text);
            from = edit.range.end;
        }
        text.push_str(&self.text[from..]);
        self.text = text;
        self.reindex();
        self.place(selections, before.1);
        self.record(batch, removed + added, before, kind);
        self.reveal_carets();
        true
    }

    fn record(
        &mut self,
        batch: Vec<Change>,
        bytes: usize,
        before: (Vec<Selection>, usize),
        kind: Kind,
    ) {
        self.redo.clear();
        let after = (self.selections.clone(), self.primary);
        match self.undo.back_mut() {
            Some(step) if !self.sealed && kind != Kind::Other && step.kind == kind => {
                step.batches.push(batch);
                step.after = after;
                step.bytes += bytes;
            }
            _ => self.undo.push_back(Step {
                batches: vec![batch],
                before,
                after,
                kind,
                bytes,
            }),
        }
        self.sealed = kind == Kind::Other;
        let mut held: usize = self.undo.iter().map(|step| step.bytes).sum();
        while held > UNDO_BYTES && self.undo.len() > 1 {
            held -= self.undo.pop_front().map_or(0, |step| step.bytes);
        }
    }

    /// Commands that place carets themselves record the final position here.
    fn finish(&mut self, selections: Vec<Selection>, primary: usize) {
        self.place(selections, primary);
        if let Some(step) = self.undo.back_mut() {
            step.after = (self.selections.clone(), self.primary);
        }
        self.reveal_carets();
    }

    pub fn seal(&mut self) {
        self.sealed = true;
    }

    pub fn undo(&mut self) -> bool {
        self.time_travel(true)
    }

    pub fn redo(&mut self) -> bool {
        self.time_travel(false)
    }

    fn time_travel(&mut self, back: bool) -> bool {
        let step = if back {
            self.undo.pop_back()
        } else {
            self.redo.pop()
        };
        let Some(step) = step else { return false };
        self.marks.clear();
        let mut swap = |batch: &Vec<Change>| {
            // Offsets describe the text after the batch. Undo walks backwards
            // so they stay valid. Redo walks forwards for the same reason.
            let mut one = |c: &Change| {
                let (out, new) = if back {
                    (&c.new, &c.old)
                } else {
                    (&c.old, &c.new)
                };
                self.text.replace_range(c.at..c.at + out.len(), new);
            };
            if back {
                batch.iter().rev().for_each(&mut one);
            } else {
                batch.iter().for_each(&mut one);
            }
        };
        if back {
            step.batches.iter().rev().for_each(&mut swap);
        } else {
            step.batches.iter().for_each(&mut swap);
        }
        self.reindex();
        let (selections, primary) = if back {
            step.before.clone()
        } else {
            step.after.clone()
        };
        self.place(selections, primary);
        self.sealed = true;
        if back {
            self.redo.push(step);
        } else {
            self.undo.push_back(step);
        }
        self.reveal_carets();
        true
    }

    // Folds

    /// Lines a heading can hide: everything up to the next heading of the same
    /// or a higher level.
    pub fn fold_range(&self, line: usize) -> Option<Range<usize>> {
        let LineKind::Heading(level) = self.kinds[line] else {
            return None;
        };
        let mut end = (line + 1..self.line_count())
            .find(|i| matches!(self.kinds[*i], LineKind::Heading(next) if next <= level))
            .unwrap_or(self.line_count());
        // Keep the blank line in front of the next heading.
        if end < self.line_count() && end > line + 1 && self.line(end - 1).trim().is_empty() {
            end -= 1;
        }
        (end > line + 1).then_some(line + 1..end)
    }

    pub fn is_folded(&self, line: usize) -> bool {
        self.folds.contains(&self.starts[line])
    }

    pub fn toggle_fold(&mut self, line: usize) {
        let at = self.starts[line];
        if self.is_folded(line) {
            self.folds.retain(|fold| *fold != at);
        } else if let Some(range) = self.fold_range(line) {
            self.folds.push(at);
            let end = self.line_range(line).end;
            let hidden = self.starts[range.start]..=self.line_range(range.end - 1).end;
            let selections = self
                .selections
                .iter()
                .map(|s| {
                    let out = |at| if hidden.contains(&at) { end } else { at };
                    Selection::new(out(s.anchor), out(s.head))
                })
                .collect();
            self.place(selections, self.primary);
        }
        self.refold();
    }

    fn refold(&mut self) {
        let mut folds = std::mem::take(&mut self.folds);
        folds.sort_unstable();
        folds.dedup();
        folds.retain(|at| {
            let line = self.line_of(*at);
            self.starts[line] == *at && self.fold_range(line).is_some()
        });
        let mut hidden: Vec<Range<usize>> = Vec::new();
        for at in &folds {
            let Some(range) = self.fold_range(self.line_of(*at)) else {
                continue;
            };
            match hidden.last_mut() {
                Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
                _ => hidden.push(range),
            }
        }
        self.folds = folds;
        self.hidden = hidden;
    }

    /// A caret must never sit in text the reader cannot see.
    fn reveal_carets(&mut self) {
        if self.hidden.is_empty() {
            return;
        }
        let lines: Vec<usize> = self
            .selections
            .iter()
            .map(|s| self.line_of(s.head))
            .collect();
        let open: Vec<usize> = self
            .folds
            .iter()
            .copied()
            .filter(|at| {
                self.fold_range(self.line_of(*at))
                    .is_some_and(|range| lines.iter().any(|line| range.contains(line)))
            })
            .collect();
        if !open.is_empty() {
            self.folds.retain(|at| !open.contains(at));
            self.refold();
        }
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.hidden.iter().any(|range| range.contains(&line))
    }

    pub fn next_line(&self, line: usize) -> Option<usize> {
        let next = line + 1;
        let next = self
            .hidden
            .iter()
            .find(|range| range.contains(&next))
            .map_or(next, |range| range.end);
        (next < self.line_count()).then_some(next)
    }

    pub fn previous_line(&self, line: usize) -> Option<usize> {
        let previous = line.checked_sub(1)?;
        Some(
            self.hidden
                .iter()
                .find(|range| range.contains(&previous))
                .map_or(previous, |range| range.start - 1),
        )
    }

    pub fn last_line(&self) -> usize {
        self.previous_line(self.line_count()).unwrap_or(0)
    }

    /// Position among the visible lines, for the scrollbar.
    pub fn visible_index(&self, line: usize) -> usize {
        let hidden: usize = self
            .hidden
            .iter()
            .take_while(|range| range.end <= line)
            .map(|range| range.len())
            .sum();
        line - hidden
    }

    pub fn visible_line(&self, index: usize) -> usize {
        let mut line = index;
        for range in &self.hidden {
            if line < range.start {
                break;
            }
            line += range.len();
        }
        line.min(self.last_line())
    }
}

/// Where an offset lands once sorted edits are applied. Text inserted at a
/// caret pushes the caret along.
fn shift(edits: &[Edit], at: usize) -> usize {
    let mut removed = 0;
    let mut added = 0;
    for edit in edits {
        if at < edit.range.start {
            break;
        }
        if at <= edit.range.end {
            return edit.range.start + added - removed + edit.text.len();
        }
        removed += edit.range.len();
        added += edit.text.len();
    }
    at + added - removed
}
