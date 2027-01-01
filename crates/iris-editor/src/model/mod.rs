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
pub(crate) type Edit = (Range<usize>, String);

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
    pub(crate) fn from_range(r: Range<usize>) -> Self {
        Self::new(r.start, r.end)
    }
    pub(crate) fn shift(&self, by: isize) -> Self {
        let (a, h) = (self.anchor, self.head);
        Self::new(a.saturating_add_signed(by), h.saturating_add_signed(by))
    }
    pub(crate) fn ordered(a: usize, b: usize, rev: bool, goal: Option<f32>) -> Self {
        let (anchor, head) = if rev { (b, a) } else { (a, b) };
        Self { anchor, head, goal }
    }
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }
}

/// Neighboring edits of the same kind share one undo step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Type,
    Delete,
    Compose,
    Other,
}

/// `(at_after, old, new)` for one edit in an undo batch.
struct Change(usize, String, String);

struct Step {
    batches: Vec<Vec<Change>>,
    before: (Vec<Selection>, usize),
    after: (Vec<Selection>, usize),
    kind: Kind,
    bytes: usize,
}

pub(crate) fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    let mut total = 0;
    for chunk in s.as_bytes().chunks(64) {
        let mut acc = 0u8;
        for &b in chunk {
            acc += u8::from((b & 0xC0) != 0x80) + u8::from(b >= 0xF0);
        }
        total += usize::from(acc);
    }
    total
}

#[derive(Default)]
pub(crate) struct Model {
    pub(crate) text: String,
    starts: Vec<usize>,
    /// Cumulative UTF-16 code units at each line start, plus total at the end.
    utf16: Vec<usize>,
    pub(crate) kinds: Vec<LineKind>,
    pub(crate) selections: Vec<Selection>,
    pub(crate) primary: usize,
    pub(crate) marks: Vec<Range<usize>>,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    sealed: bool,
    folds: Vec<usize>,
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
            starts: vec![0],
            utf16: vec![0, 0],
            kinds: vec![LineKind::Text],
            selections: vec![Selection::caret(0)],
            sealed: true,
            limit: usize::MAX,
            multiline,
            ..Self::default()
        }
    }

    pub fn line_count(&self) -> usize {
        self.starts.len()
    }
    pub fn total_utf16(&self) -> usize {
        self.utf16[self.starts.len()]
    }
    pub fn primary(&self) -> Selection {
        self.selections[self.primary]
    }
    pub fn undo(&mut self) -> bool {
        self.time_travel(true)
    }
    pub fn redo(&mut self) -> bool {
        self.time_travel(false)
    }

    pub fn load(&mut self, text: &str) {
        let (find, conceal) = (std::mem::take(&mut self.find), self.conceal.take());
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

    pub fn clean(&self, text: &str) -> String {
        self.clean_with_utf16(text, None).0
    }

    pub fn clean_with_utf16(
        &self,
        text: &str,
        sel: Option<Range<usize>>,
    ) -> (String, Option<Range<usize>>) {
        let ok = |b: u8| {
            (b >= 0x20 && b != 0x7f && b != 0xc2) || b == b'\t' || (self.multiline && b == b'\n')
        };
        if sel.is_none() && text.bytes().all(ok) {
            return (text.to_owned(), None);
        }
        let (mut out, mut chars) = (String::with_capacity(text.len()), text.chars().peekable());
        let (mut u16p, mut s0, mut s1) = (0, None, None);
        while let Some(c) = chars.next() {
            if let Some(s) = &sel {
                s0 = s0.or((u16p >= s.start).then_some(out.len()));
                s1 = s1.or((u16p >= s.end).then_some(out.len()));
            }
            u16p += c.len_utf16();
            match c {
                '\r' if chars.peek() == Some(&'\n') => {}
                '\r' | '\n' => out.push(if self.multiline { '\n' } else { ' ' }),
                '\t' => out.push('\t'),
                c if !c.is_control() => out.push(c),
                _ => {}
            }
        }
        let mapped = sel.map(|_| {
            let (a, b) = (s0.unwrap_or(out.len()), s1.unwrap_or(out.len()));
            a.min(b)..a.max(b)
        });
        (out, mapped)
    }

    pub fn line_of(&self, at: usize) -> usize {
        self.starts.partition_point(|s| *s <= at) - 1
    }

    pub fn line_range(&self, line: usize) -> Range<usize> {
        self.starts[line]..self.starts.get(line + 1).map_or(self.text.len(), |n| n - 1)
    }

    pub fn line_span(&self, lines: Range<usize>) -> Range<usize> {
        self.starts[lines.start]..self.line_range(lines.end - 1).end
    }

    pub fn line(&self, line: usize) -> &str {
        &self.text[self.line_range(line)]
    }

    fn line_u16(&self, line: usize) -> (usize, usize, usize, bool) {
        let (ls, us) = (self.starts[line], self.utf16[line]);
        let ns = self.starts.get(line + 1).map_or(self.text.len(), |&n| n);
        (ls, ns, us, ns - ls == self.utf16[line + 1] - us)
    }

    pub fn utf16_at(&self, at: usize) -> usize {
        let at = at.min(self.text.len());
        if self.text.len() == self.total_utf16() {
            return at;
        }
        let (ls, _, us, ascii) = self.line_u16(self.line_of(at));
        us + if ascii {
            at - ls
        } else {
            utf16_len(&self.text[ls..at])
        }
    }

    pub fn byte_at_utf16(&self, at: usize) -> usize {
        if at >= self.total_utf16() {
            return self.text.len();
        }
        if self.text.len() == self.total_utf16() {
            return at;
        }
        let u = &self.utf16[..self.starts.len()];
        let line = u.partition_point(|&v| v <= at).saturating_sub(1);
        let (ls, ns, us, ascii) = self.line_u16(line);
        if ascii {
            return ls + (at - us);
        }
        let mut units = 0;
        for (i, c) in self.text[ls..ns].char_indices() {
            if units >= at - us {
                return ls + i;
            }
            units += c.len_utf16();
        }
        ns
    }

    pub fn atoms(&self, line: usize) -> Vec<Atom> {
        let Some(conceal) = self.conceal.as_deref() else {
            return Vec::new();
        };
        if self.kinds[line].is_code() {
            return Vec::new();
        }
        let r = self.line_range(line);
        let mut out = markdown::atoms(&self.text[r.clone()], conceal);
        for a in &mut out {
            a.range = a.range.start + r.start..a.range.end + r.start;
            a.hidden = a.hidden.start + r.start..a.hidden.end + r.start;
        }
        out
    }

    pub(super) fn drop_unseen(&self, mut found: Vec<Range<usize>>) -> Vec<Range<usize>> {
        let Some(conceal) = self.conceal.as_deref() else {
            return found;
        };
        let (mut cached, mut hidden) = (usize::MAX, Vec::new());
        found.retain(|r| {
            let f = self.line_of(r.start);
            let l = if r.end <= self.line_range(f).end {
                f
            } else {
                self.line_of(r.end - 1)
            };
            for line in f..=l {
                if line != cached {
                    hidden.clear();
                    if !self.kinds[line].is_code() {
                        let lr = self.line_range(line);
                        markdown::scan_concealed(&self.text[lr.clone()], conceal, |_, h, _| {
                            hidden.push(lr.start + h.start..lr.start + h.end)
                        });
                    }
                    cached = line;
                }
                if hidden.iter().any(|h| r.end > h.start && h.end > r.start) {
                    return false;
                }
            }
            true
        });
        found
    }

    pub fn primary_mark(&self) -> Option<Range<usize>> {
        let h = self.primary().head;
        self.marks
            .iter()
            .find(|m| m.start <= h && h <= m.end)
            .or(self.marks.first())
            .cloned()
    }

    pub fn select(&mut self, selections: Vec<Selection>, primary: usize) {
        self.marks.clear();
        self.place(selections, primary);
        self.sealed = true;
        self.reveal_carets();
    }

    pub fn select_one(&mut self, s: Selection) {
        self.select(vec![s], 0);
    }

    fn place(&mut self, mut sels: Vec<Selection>, primary: usize) {
        for s in &mut sels {
            (s.anchor, s.head) = (self.boundary(s.anchor), self.boundary(s.head));
        }
        if sels.len() <= 1 {
            self.selections = if sels.is_empty() {
                vec![Selection::caret(0)]
            } else {
                sels
            };
            self.primary = 0;
            return;
        }
        let mut all: Vec<_> = sels
            .into_iter()
            .enumerate()
            .map(|(i, s)| (s, i == primary))
            .collect();
        all.sort_by_key(|(s, _)| (s.range().start, s.range().end));
        self.selections.clear();
        self.primary = 0;
        for (next, main) in all {
            if let Some(last) = self.selections.last_mut() {
                let (a, b) = (last.range(), next.range());
                if b.start < a.end || (b.start == a.end && (a.is_empty() || b.is_empty())) {
                    let lead = if main { next } else { *last };
                    *last = Selection::ordered(
                        a.start,
                        a.end.max(b.end),
                        lead.head < lead.anchor,
                        lead.goal,
                    );
                    if main {
                        self.primary = self.selections.len() - 1;
                    }
                    continue;
                }
            }
            if main {
                self.primary = self.selections.len();
            }
            self.selections.push(next);
        }
    }

    fn boundary(&self, mut at: usize) -> usize {
        at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    fn reindex(&mut self) {
        self.starts.clear();
        self.utf16.clear();
        self.kinds.clear();
        let (mut fence, mut at, mut u16_at) = (None, 0, 0);
        for line in self.text.split('\n') {
            self.starts.push(at);
            self.utf16.push(u16_at);
            self.kinds.push(markdown::classify_line(line, &mut fence));
            at += line.len() + 1;
            u16_at += utf16_len(line) + 1;
        }
        self.utf16.push(u16_at - 1);
        self.refold();
        self.search();
        self.revision += 1;
    }

    fn apply_single_raw(&mut self, range: Range<usize>, new_text: &str) {
        let (first, old_last) = (self.line_of(range.start), self.line_of(range.end));
        let old = &self.kinds[first..=old_last];
        let all_plain = old.iter().all(|k| !k.is_code());
        let all_code = old.iter().all(|k| *k == LineKind::Code);
        let bd = new_text.len() as isize - range.len() as isize;
        let ud = utf16_len(new_text) as isize - utf16_len(&self.text[range.clone()]) as isize;
        let start = range.start;
        self.text.replace_range(range, new_text);

        let mut added = 0;
        if first != old_last || new_text.as_bytes().contains(&b'\n') {
            let (mut ns, mut nu) = (Vec::new(), Vec::new());
            let mut ab = start;
            let mut au = self.utf16[first] + utf16_len(&self.text[self.starts[first]..start]);
            for seg in new_text.split('\n') {
                ab += seg.len() + 1;
                au += utf16_len(seg) + 1;
                ns.push(ab);
                nu.push(au);
            }
            ns.pop();
            nu.pop();
            added = ns.len();
            let sp = first + 1..old_last + 1;
            self.starts.splice(sp.clone(), ns);
            self.utf16.splice(sp.clone(), nu);
            self.kinds
                .splice(sp, std::iter::repeat_n(LineKind::Text, added));
        }
        let tail = first + 1 + added;
        if bd != 0 {
            self.starts[tail..]
                .iter_mut()
                .for_each(|v| *v = v.wrapping_add_signed(bd));
        }
        if ud != 0 {
            self.utf16[tail..]
                .iter_mut()
                .for_each(|v| *v = v.wrapping_add_signed(ud));
        }
        let new_last = first + added;

        let fence = (!all_plain && !all_code)
            || (first..=new_last).any(|l| markdown::is_fence_like(self.line(l)));
        if fence {
            self.kinds = markdown::line_kinds(&self.text);
        } else {
            for l in first..=new_last {
                self.kinds[l] = if all_code {
                    LineKind::Code
                } else {
                    markdown::classify_line(self.line(l), &mut None)
                };
            }
        }
        if !self.folds.is_empty() {
            self.refold();
        }
        if fence && self.conceal.is_some() {
            self.search();
        } else {
            self.search_region(first, new_last, bd);
        }
        self.revision += 1;
    }

    fn apply_raw(&mut self, edits: &[(Range<usize>, &str)], inc: bool) {
        if !self.folds.is_empty() {
            let mut sh = shift_cursor(edits);
            for at in &mut self.folds {
                *at = sh(*at);
            }
        }
        if let [(r, new)] = edits {
            if inc {
                self.apply_single_raw(r.clone(), new);
            } else {
                self.text.replace_range(r.clone(), new);
            }
            return;
        }
        let delta: isize = edits
            .iter()
            .map(|(r, s)| s.len() as isize - r.len() as isize)
            .sum();
        let (mut out, mut from) = (
            String::with_capacity(self.text.len().wrapping_add_signed(delta)),
            0,
        );
        for (r, ins) in edits {
            out.push_str(&self.text[from..r.start]);
            out.push_str(ins);
            from = r.end;
        }
        out.push_str(&self.text[from..]);
        self.text = out;
        if inc {
            self.reindex();
        }
    }

    pub(crate) fn apply(
        &mut self,
        edits: Vec<Edit>,
        after: Option<(Vec<Selection>, usize)>,
        kind: Kind,
    ) -> bool {
        debug_assert!(edits.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        let edits: Vec<_> = edits
            .into_iter()
            .filter(|(r, t)| self.text[r.clone()] != *t)
            .collect();
        if edits.is_empty() {
            if let Some((sels, p)) = after {
                self.place(sels, p);
                self.reveal_carets();
            }
            return true;
        }
        let (rm, add) = edits
            .iter()
            .fold((0, 0), |(r, a), (rng, t)| (r + rng.len(), a + t.len()));
        if self.text.len() - rm + add > self.limit {
            return false;
        }
        self.marks.clear();
        let before = (self.selections.clone(), self.primary);
        let mut raw = Vec::with_capacity(edits.len());
        let mut batch = Vec::with_capacity(edits.len());
        let mut delta = 0isize;
        for (r, t) in &edits {
            raw.push((r.clone(), t.as_str()));
            let at = r.start.wrapping_add_signed(delta);
            delta += t.len() as isize - r.len() as isize;
            batch.push(Change(at, self.text[r.clone()].to_owned(), t.clone()));
        }
        let (sels, primary) = after.unwrap_or_else(|| {
            let mut sh = shift_cursor(&raw);
            let f = |s: &Selection| {
                let r = s.range();
                Selection::ordered(sh(r.start), sh(r.end), s.head < s.anchor, None)
            };
            (self.selections.iter().map(f).collect(), before.1)
        });
        self.apply_raw(&raw, true);
        self.place(sels, primary);
        self.redo.clear();
        let (after, bytes) = ((self.selections.clone(), self.primary), rm + add);
        let batches = vec![batch];
        match self.undo.back_mut() {
            Some(step) if !self.sealed && kind != Kind::Other && step.kind == kind => {
                step.batches.extend(batches);
                step.after = after;
                step.bytes += bytes;
            }
            _ => self.undo.push_back(Step {
                batches,
                before,
                after,
                kind,
                bytes,
            }),
        }
        self.sealed = kind == Kind::Other;
        let mut held: usize = self.undo.iter().map(|s| s.bytes).sum();
        while held > UNDO_BYTES && self.undo.len() > 1 {
            held -= self.undo.pop_front().map_or(0, |s| s.bytes);
        }
        self.reveal_carets();
        true
    }

    fn time_travel(&mut self, back: bool) -> bool {
        let step = if back {
            self.undo.pop_back()
        } else {
            self.redo.pop()
        };
        let Some(step) = step else { return false };
        self.marks.clear();
        let single = step.batches.len() == 1 && step.batches[0].len() == 1;
        let n = step.batches.len();
        for i in 0..n {
            let batch = &step.batches[if back { n - 1 - i } else { i }];
            let (mut raw, mut d) = (Vec::with_capacity(batch.len()), 0isize);
            for Change(at, old, new) in batch {
                let edit = if back {
                    (*at..*at + new.len(), old.as_str())
                } else {
                    let orig = at.wrapping_add_signed(-d);
                    d += new.len() as isize - old.len() as isize;
                    (orig..orig + old.len(), new.as_str())
                };
                raw.push(edit);
            }
            self.apply_raw(&raw, single);
        }
        if !single {
            self.reindex();
        }
        let (sels, p) = if back { &step.before } else { &step.after };
        self.place(sels.clone(), *p);
        self.sealed = true;
        if back {
            self.redo.push(step);
        } else {
            self.undo.push_back(step);
        }
        self.reveal_carets();
        true
    }

    pub fn fold_range(&self, line: usize) -> Option<Range<usize>> {
        let LineKind::Heading(lvl) = self.kinds[line] else {
            return None;
        };
        let end_of = |k: &LineKind| matches!(k, LineKind::Heading(n) if *n <= lvl);
        let mut end = self.kinds[line + 1..]
            .iter()
            .position(end_of)
            .map_or(self.line_count(), |i| line + 1 + i);
        if end < self.line_count() && end > line + 1 && self.line(end - 1).trim().is_empty() {
            end -= 1;
        }
        (end > line + 1).then_some(line + 1..end)
    }

    pub fn is_folded(&self, line: usize) -> bool {
        self.folds.binary_search(&self.starts[line]).is_ok()
    }

    pub fn toggle_fold(&mut self, line: usize) {
        let at = self.starts[line];
        if let Ok(pos) = self.folds.binary_search(&at) {
            self.folds.remove(pos);
        } else if let Some(r) = self.fold_range(line) {
            self.marks.clear();
            self.folds.push(at);
            let (end, hid) = (self.line_range(line).end, self.line_span(r));
            let out = |p| {
                if hid.start <= p && p <= hid.end {
                    end
                } else {
                    p
                }
            };
            let sels = self
                .selections
                .iter()
                .map(|s| Selection::new(out(s.anchor), out(s.head)));
            self.place(sels.collect(), self.primary);
        }
        self.refold();
    }

    fn refold(&mut self) {
        let mut folds = std::mem::take(&mut self.folds);
        folds.sort_unstable();
        folds.dedup();
        let (mut kept, mut hidden) = (Vec::with_capacity(folds.len()), Vec::<Range<usize>>::new());
        for at in folds {
            let line = self.line_of(at);
            if self.starts[line] == at
                && let Some(r) = self.fold_range(line)
            {
                kept.push(at);
                match hidden.last_mut() {
                    Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                    _ => hidden.push(r),
                }
            }
        }
        self.folds = kept;
        self.hidden = hidden;
    }

    fn reveal_carets(&mut self) {
        if self.hidden.is_empty() {
            return;
        }
        let hit: Vec<_> = self
            .selections
            .iter()
            .flat_map(|s| [self.line_of(s.head), self.line_of(s.anchor)])
            .filter(|&l| self.is_hidden(l))
            .collect();
        if !hit.is_empty() {
            for at in std::mem::take(&mut self.folds) {
                let covers = self.fold_range(self.line_of(at));
                if !covers.is_some_and(|r| hit.iter().any(|l| r.contains(l))) {
                    self.folds.push(at);
                }
            }
            self.refold();
        }
    }

    fn hidden_at(&self, line: usize) -> Option<&Range<usize>> {
        if self.hidden.len() <= 8 {
            return self.hidden.iter().find(|r| r.start <= line && line < r.end);
        }
        let i = self.hidden.partition_point(|r| r.end <= line);
        self.hidden.get(i).filter(|r| r.start <= line)
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        self.hidden_at(line).is_some()
    }

    pub fn next_line(&self, line: usize) -> Option<usize> {
        let next = self.hidden_at(line + 1).map_or(line + 1, |r| r.end);
        (next < self.line_count()).then_some(next)
    }

    pub fn previous_line(&self, line: usize) -> Option<usize> {
        let prev = line.checked_sub(1)?;
        Some(self.hidden_at(prev).map_or(prev, |r| r.start - 1))
    }

    pub fn last_line(&self) -> usize {
        self.previous_line(self.line_count()).unwrap_or(0)
    }

    pub fn visible_index(&self, line: usize) -> usize {
        line - self
            .hidden
            .iter()
            .take_while(|r| r.end <= line)
            .map(Range::len)
            .sum::<usize>()
    }

    pub fn visible_line(&self, mut line: usize) -> usize {
        for r in &self.hidden {
            if line < r.start {
                break;
            }
            line += r.len();
        }
        line.min(self.last_line())
    }
}

fn shift_cursor<'a>(edits: &'a [(Range<usize>, &'a str)]) -> impl FnMut(usize) -> usize + 'a {
    let (mut i, mut delta) = (0, 0isize);
    move |at: usize| {
        while let Some((r, ins)) = edits.get(i) {
            if r.end < at {
                delta += ins.len() as isize - r.len() as isize;
                i += 1;
            } else {
                break;
            }
        }
        if let Some((r, ins)) = edits.get(i)
            && at >= r.start
        {
            return r.start.wrapping_add_signed(delta) + ins.len();
        }
        at.wrapping_add_signed(delta)
    }
}
