//! Text, carets, undo and folds. Nothing here touches the window.
mod commands;
mod find;
mod motion;
#[cfg(test)]
mod tests;

use crate::markdown::{self, Atom, LineKind};
use std::{borrow::Cow, collections::VecDeque, ops::Range, rc::Rc};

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
    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub(crate) fn shift(&self, d: isize) -> Self {
        Self::new(
            self.anchor.saturating_add_signed(d),
            self.head.saturating_add_signed(d),
        )
    }
    pub(crate) fn ordered(a: usize, b: usize, rev: bool, goal: Option<f32>) -> Self {
        let (anchor, head) = if rev { (b, a) } else { (a, b) };
        Self { anchor, head, goal }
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
    const HI: u64 = 0x8080_8080_8080_8080;
    let (chunks, rem) = s.as_bytes().as_chunks::<8>();
    let mut total = 0usize;
    for c in chunks {
        let w = u64::from_ne_bytes(*c);
        if w & HI == 0 {
            total += 8;
        } else {
            let cont = ((w & !(w << 1)) & HI).count_ones() as usize;
            let surr = ((w & (w << 1) & (w << 2) & (w << 3)) & HI).count_ones() as usize;
            total += 8 - cont + surr;
        }
    }
    for &b in rem {
        total += usize::from((b & 0xC0) != 0x80) + usize::from(b >= 0xF0);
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
    /// `(heading_line, next_peer_or_higher_heading_line_or_eof)` sorted by line.
    headings: Vec<(usize, usize)>,
    pub(crate) selections: Vec<Selection>,
    pub(crate) primary: usize,
    pub(crate) marks: Vec<Range<usize>>,
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    sealed: bool,
    folds: Vec<usize>,
    /// `(hidden_line_range, cumulative_hidden_lines_strictly_before_range)`
    hidden: Vec<(Range<usize>, usize)>,
    hidden_total: usize,
    scratch: String,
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
    /// A save can arrive while an input method is replacing a selection.
    /// Recover the last committed bytes from that pending undo step only.
    pub fn committed_text(&self) -> Cow<'_, str> {
        if self.marks.is_empty() {
            return Cow::Borrowed(&self.text);
        }
        let mut text = self.text.clone();
        let step = self.undo.back().expect("marked input owns one step");
        for batch in step.batches.iter().rev() {
            for Change(at, old, new) in batch.iter().rev() {
                text.replace_range(*at..*at + new.len(), old);
            }
        }
        Cow::Owned(text)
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
    pub fn is_folded(&self, line: usize) -> bool {
        self.folds.binary_search(&self.starts[line]).is_ok()
    }
    pub fn is_hidden(&self, line: usize) -> bool {
        self.hidden_at(line).is_some()
    }
    pub fn last_line(&self) -> usize {
        self.previous_line(self.line_count()).unwrap_or(0)
    }
    pub fn undo(&mut self) -> bool {
        self.commit();
        self.time_travel(true)
    }
    pub fn redo(&mut self) -> bool {
        self.commit();
        self.time_travel(false)
    }
    pub fn clean(&self, text: &str) -> String {
        self.clean_with_utf16(text, None).0
    }
    pub fn select_one(&mut self, s: Selection) {
        self.select(vec![s], 0);
    }

    pub fn load(&mut self, text: &str) {
        let (find, conceal, rev) = (
            std::mem::take(&mut self.find),
            self.conceal.take(),
            self.revision + 1,
        );
        *self = Self {
            limit: self.limit,
            find,
            revision: rev,
            conceal,
            ..Self::new(self.multiline)
        };
        self.text = self.clean(text);
        self.reindex();
    }

    pub fn clean_with_utf16(
        &self,
        text: &str,
        sel: Option<Range<usize>>,
    ) -> (String, Option<Range<usize>>) {
        let b = text.as_bytes();
        let clean_byte = |(i, &c): (usize, &u8)| {
            let non_c1 = c != 0xc2 || b.get(i + 1).is_none_or(|&n| n >= 0xa0);
            (c >= 0x20 && c != 0x7f && non_c1) || c == b'\t' || (self.multiline && c == b'\n')
        };
        if sel.is_none() && b.iter().enumerate().all(clean_byte) {
            return (text.to_owned(), None);
        }
        let (mut out, mut chars) = (String::with_capacity(text.len()), text.chars().peekable());
        let (mut u16p, mut s0, mut s1) = (0, None, None);
        let (lo, hi) = sel
            .as_ref()
            .map_or((0, 0), |s| (s.start.min(s.end), s.start.max(s.end)));
        while let Some(c) = chars.next() {
            if sel.is_some() {
                s0 = s0.or((u16p >= lo).then_some(out.len()));
                s1 = s1.or((u16p >= hi).then_some(out.len()));
                u16p += c.len_utf16();
            }
            match c {
                '\r' if chars.peek() == Some(&'\n') => {}
                '\r' | '\n' => out.push(if self.multiline { '\n' } else { ' ' }),
                '\t' => out.push('\t'),
                c if !c.is_control() => out.push(c),
                _ => {}
            }
        }
        let (a, b) = (s0.unwrap_or(out.len()), s1.unwrap_or(out.len()));
        (out, sel.map(|_| a.min(b)..a.max(b)))
    }

    fn line_u16(&self, line: usize) -> (usize, usize, usize, bool) {
        let (ls, us) = (self.starts[line], self.utf16[line]);
        let ns = self
            .starts
            .get(line + 1)
            .copied()
            .unwrap_or(self.text.len());
        (ls, ns, us, ns - ls == self.utf16[line + 1] - us)
    }

    pub fn utf16_at(&self, at: usize) -> usize {
        let at = self.boundary(at);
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
        let (mut cached, mut hidden, mut cur, n) =
            (usize::MAX, Vec::new(), 0usize, self.starts.len());
        let adv = |at: usize, c: &mut usize| -> usize {
            if *c + 1 < n && self.starts[*c + 1] <= at {
                *c += if *c + 2 < n && self.starts[*c + 2] > at {
                    1
                } else {
                    self.starts[*c..].partition_point(|&s| s <= at) - 1
                };
            }
            *c
        };
        found.retain(|r| {
            let f = adv(r.start, &mut cur);
            let f_end = self.starts.get(f + 1).map_or(self.text.len(), |s| s - 1);
            if r.end <= f_end && !self.text.as_bytes()[r.start..f_end].contains(&b')') {
                return true;
            }
            let l = if r.end <= f_end {
                f
            } else {
                adv(r.end - 1, &mut { f })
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
            .get(self.primary)
            .filter(|m| m.start <= h && h <= m.end)
            .or_else(|| self.marks.iter().find(|m| m.start <= h && h <= m.end))
            .or(self.marks.first())
            .cloned()
    }

    pub fn select(&mut self, selections: Vec<Selection>, primary: usize) {
        self.commit();
        self.place(selections, primary);
        self.reveal_carets();
    }

    fn place(&mut self, mut sels: Vec<Selection>, p: usize) {
        for s in &mut sels {
            (s.anchor, s.head) = (self.boundary(s.anchor), self.boundary(s.head));
        }
        if sels.len() <= 1 {
            if sels.is_empty() {
                sels.push(Selection::caret(0));
            }
            (self.selections, self.primary) = (sels, 0);
            return;
        }
        let mut all: Vec<_> = sels
            .into_iter()
            .enumerate()
            .map(|(i, s)| (s, i == p))
            .collect();
        all.sort_by_key(|(s, _)| (s.range().start, s.range().end));
        self.selections.clear();
        self.primary = 0;
        for (next, main) in all {
            if let Some(last) = self.selections.last_mut() {
                let (a, b) = (last.range(), next.range());
                if b.start < a.end || (b.start == a.end && (a.is_empty() || b.is_empty())) {
                    let lead = if main { next } else { *last };
                    let rev = lead.head < lead.anchor;
                    *last = Selection::ordered(a.start, a.end.max(b.end), rev, lead.goal);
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

    pub(crate) fn boundary(&self, mut at: usize) -> usize {
        at = at.min(self.text.len());
        while !self.text.is_char_boundary(at) {
            at -= 1;
        }
        at
    }

    fn rebuild_headings(&mut self) {
        self.headings.clear();
        let (n, mut stack, mut top) = (self.kinds.len(), [(0usize, 0u8); 6], 0usize);
        for (line, &kind) in self.kinds.iter().enumerate() {
            if let LineKind::Heading(lvl) = kind {
                let trim = line - usize::from(line > 0 && self.line(line - 1).trim().is_empty());
                while top > 0 && stack[top - 1].1 >= lvl {
                    top -= 1;
                    let h = &mut self.headings[stack[top].0];
                    h.1 = if line > h.0 + 1 { trim } else { line };
                }
                stack[top] = (self.headings.len(), lvl);
                top += 1;
                self.headings.push((line, n));
            }
        }
    }

    fn reindex(&mut self) {
        let est = (self.text.len() / 48).max(1);
        self.starts.clear();
        self.utf16.clear();
        self.kinds.clear();
        self.starts.reserve(est);
        self.utf16.reserve(est + 1);
        self.kinds.reserve(est);
        let (mut fence, mut at, mut u16_at) = (None, 0, 0);
        for line in self.text.split('\n') {
            self.starts.push(at);
            self.utf16.push(u16_at);
            self.kinds.push(markdown::classify_line(line, &mut fence));
            at += line.len() + 1;
            u16_at += utf16_len(line) + 1;
        }
        self.utf16.push(u16_at - 1);
        self.rebuild_headings();
        self.refold();
        self.search();
    }

    fn splice_text(&mut self, edits: &[(Range<usize>, &str)]) {
        if let [(r, ins)] = edits {
            return self.text.replace_range(r.clone(), ins);
        }
        let delta: isize = edits
            .iter()
            .map(|(r, s)| s.len() as isize - r.len() as isize)
            .sum();
        let first = edits[0].0.start;
        self.scratch.clear();
        self.scratch
            .reserve((self.text.len() - first).wrapping_add_signed(delta));
        let mut from = first;
        for (r, ins) in edits {
            self.scratch.push_str(&self.text[from..r.start]);
            self.scratch.push_str(ins);
            from = r.end;
        }
        self.scratch.push_str(&self.text[from..]);
        if delta > 0 {
            self.text.reserve(delta as usize);
        }
        self.text.truncate(first);
        self.text.push_str(&self.scratch);
    }

    fn finish_kinds(&mut self, fence: bool, heading: bool) {
        if fence {
            self.kinds = markdown::line_kinds(&self.text);
        }
        if fence || heading {
            self.rebuild_headings();
        }
        if !self.folds.is_empty() {
            self.refold();
        }
    }

    fn apply_single_multiline(&mut self, range: Range<usize>, new_text: &str) {
        let (first, old_last) = (self.line_of(range.start), self.line_of(range.end));
        let old = &self.kinds[first..=old_last];
        // Indented code can become plain text by editing its own prefix.
        let all_plain = old
            .iter()
            .all(|k| !matches!(k, LineKind::Fence | LineKind::Code));
        let all_code = old.iter().all(|k| *k == LineKind::Code);
        let mut heading = old.iter().any(|k| matches!(k, LineKind::Heading(_)));
        let bd = new_text.len() as isize - range.len() as isize;
        let ud = utf16_len(new_text) as isize - utf16_len(&self.text[range.clone()]) as isize;
        let (start, mut ns, mut nu) = (range.start, Vec::new(), Vec::new());
        self.text.replace_range(range, new_text);
        let mut ab = start;
        let mut au = self.utf16[first] + utf16_len(&self.text[self.starts[first]..start]);
        for seg in new_text.split('\n') {
            (ab, au) = (ab + seg.len() + 1, au + utf16_len(seg) + 1);
            ns.push(ab);
            nu.push(au);
        }
        ns.pop();
        nu.pop();
        let (added, sp) = (ns.len(), first + 1..old_last + 1);
        self.starts.splice(sp.clone(), ns);
        self.utf16.splice(sp.clone(), nu);
        self.kinds
            .splice(sp, std::iter::repeat_n(LineKind::Text, added));
        shift_offsets(&mut self.starts[first + 1 + added..], bd);
        shift_offsets(&mut self.utf16[first + 1 + added..], ud);
        let new_last = first + added;
        let fence = (!all_plain && !all_code)
            || (first..=new_last).any(|l| markdown::is_fence_like(self.line(l)));
        if !fence {
            for l in first..=new_last {
                let k = if all_code {
                    LineKind::Code
                } else {
                    markdown::classify_line(self.line(l), &mut None)
                };
                heading |= matches!(k, LineKind::Heading(_));
                self.kinds[l] = k;
            }
        }
        heading |= added != old_last - first
            || matches!(self.kinds.get(new_last + 1), Some(LineKind::Heading(_)));
        self.finish_kinds(fence, heading);
        if fence && self.conceal.is_some() {
            self.search()
        } else {
            self.search_region(first, new_last, bd)
        }
    }

    fn shift_folds(&mut self, edits: &[(Range<usize>, &str)]) {
        let (mut i, mut delta) = (0, 0isize);
        for at in &mut self.folds {
            while let Some((r, ins)) = edits.get(i).filter(|(r, _)| r.end < *at) {
                delta += ins.len() as isize - r.len() as isize;
                i += 1;
            }
            *at = match edits.get(i) {
                Some((r, ins)) if r.end == *at => r.start.wrapping_add_signed(delta) + ins.len(),
                Some((r, _)) if r.start == *at => r.start.wrapping_add_signed(delta),
                Some((r, ins)) if r.start < *at => {
                    r.start.wrapping_add_signed(delta) + ins.rfind('\n').map_or(0, |p| p + 1)
                }
                _ => at.wrapping_add_signed(delta),
            };
        }
    }

    fn apply_raw(&mut self, edits: &[(Range<usize>, &str)], inc: bool) {
        if !self.folds.is_empty() {
            self.shift_folds(edits);
        }
        if !inc {
            return self.splice_text(edits);
        }
        let line_preserving = edits.iter().all(|(r, ins)| {
            !ins.as_bytes().contains(&b'\n') && !self.text[r.clone()].as_bytes().contains(&b'\n')
        });
        if !line_preserving {
            if let [(r, new)] = edits {
                return self.apply_single_multiline(r.clone(), new);
            }
            self.splice_text(edits);
            return self.reindex();
        }
        let (mut touched, mut had_fh) = (Vec::<(usize, isize, isize)>::new(), false);
        let (mut cur, n_lines) = (self.line_of(edits[0].0.start), self.starts.len());
        for (r, ins) in edits {
            if cur + 1 < n_lines && self.starts[cur + 1] <= r.start {
                cur += self.starts[cur..].partition_point(|&s| s <= r.start) - 1;
            }
            let bd = ins.len() as isize - r.len() as isize;
            let ud = utf16_len(ins) as isize - utf16_len(&self.text[r.clone()]) as isize;
            match touched.last_mut() {
                Some((l, lb, lu)) if *l == cur => (*lb, *lu) = (*lb + bd, *lu + ud),
                _ => {
                    had_fh |= matches!(self.kinds[cur], LineKind::Fence | LineKind::Heading(_))
                        || matches!(self.kinds.get(cur + 1), Some(LineKind::Heading(_)));
                    touched.push((cur, bd, ud));
                }
            }
        }
        self.splice_text(edits);
        let (mut prev_l, mut cum_b, mut cum_u) = (touched[0].0, 0isize, 0isize);
        for &(line, bd, ud) in &touched {
            shift_offsets(&mut self.starts[prev_l + 1..=line], cum_b);
            shift_offsets(&mut self.utf16[prev_l + 1..=line], cum_u);
            (prev_l, cum_b, cum_u) = (line, cum_b + bd, cum_u + ud);
        }
        shift_offsets(&mut self.starts[prev_l + 1..], cum_b);
        shift_offsets(&mut self.utf16[prev_l + 1..], cum_u);
        let (mut fence_changed, mut heading_changed) = (false, had_fh);
        for &(l, _, _) in &touched {
            let s = self.line(l);
            if self.kinds[l] == LineKind::Fence || markdown::is_fence_like(s) {
                fence_changed = true;
                break;
            }
            if self.kinds[l] != LineKind::Code {
                let k = markdown::classify_line(s, &mut None);
                heading_changed |= matches!(k, LineKind::Heading(_));
                self.kinds[l] = k;
            }
        }
        self.finish_kinds(fence_changed, heading_changed);
        if !self.find.query().is_empty() {
            if (fence_changed && self.conceal.is_some())
                || self.find.query().as_bytes().contains(&b'\n')
                || touched.len() > 64
            {
                self.search();
            } else {
                for &(l, bd, _) in &touched {
                    self.search_region(l, l, bd);
                }
            }
        }
    }

    pub(crate) fn apply(
        &mut self,
        mut edits: Vec<Edit>,
        after: Option<(Vec<Selection>, usize)>,
        kind: Kind,
    ) -> bool {
        debug_assert!(edits.windows(2).all(|w| w[0].0.end <= w[1].0.start));
        edits.retain(|(r, t)| self.text[r.clone()] != *t);
        if edits.is_empty() {
            if let Some((sels, p)) = after {
                self.place(sels, p);
                self.reveal_carets();
            }
            return true;
        }
        let (rm, add) = edits
            .iter()
            .fold((0, 0), |(r, a), (g, t)| (r + g.len(), a + t.len()));
        if self.text.len() - rm + add > self.limit {
            return false;
        }
        if kind != Kind::Compose && !self.marks.is_empty() {
            self.commit();
        }
        let before = (self.selections.clone(), self.primary);
        let raw: Vec<_> = edits.iter().map(|(r, t)| (r.clone(), t.as_str())).collect();
        let (sels, primary) = after.unwrap_or_else(|| {
            let mut sh = shift_cursor(&raw);
            let f = |s: &Selection| {
                let (r, rev) = (s.range(), s.head < s.anchor);
                Selection::ordered(sh(r.start, false), sh(r.end, !s.is_empty()), rev, None)
            };
            (self.selections.iter().map(f).collect(), before.1)
        });
        let can_merge = kind == Kind::Compose || (!self.sealed && kind != Kind::Other);
        let merged = can_merge
            && self
                .undo
                .back_mut()
                .is_some_and(|s| s.kind == kind && try_coalesce_batch(s, &self.text, &edits));
        let batch = (!merged).then(|| {
            let (mut b, mut delta) = (Vec::with_capacity(edits.len()), 0isize);
            for (r, t) in &edits {
                let at = r.start.wrapping_add_signed(delta);
                delta += t.len() as isize - r.len() as isize;
                b.push(Change(at, self.text[r.clone()].to_owned(), t.clone()));
            }
            b
        });
        self.apply_raw(&raw, true);
        self.place(sels, primary);
        let after = (self.selections.clone(), self.primary);
        if merged {
            self.undo.back_mut().unwrap().after = after;
        } else if let Some(batch) = batch {
            let bytes = rm + add;
            match self.undo.back_mut() {
                Some(step) if can_merge && step.kind == kind => {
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
        }
        self.sealed = kind == Kind::Other;
        if kind != Kind::Compose {
            self.record_edit();
        }
        self.reveal_carets();
        true
    }

    fn record_edit(&mut self) {
        self.revision += 1;
        self.redo.clear();
        let mut held: usize = self.undo.iter().map(|s| s.bytes).sum();
        while held > UNDO_BYTES && self.undo.len() > 1 {
            held -= self.undo.pop_front().map_or(0, |s| s.bytes);
        }
    }

    fn time_travel(&mut self, back: bool) -> bool {
        let step = if back {
            self.undo.pop_back()
        } else {
            self.redo.pop()
        };
        let Some(step) = step else { return false };
        self.replay(&step, back);
        self.revision += 1;
        if back {
            self.redo.push(step);
        } else {
            self.undo.push_back(step);
        }
        true
    }

    fn replay(&mut self, step: &Step, back: bool) {
        let (one, n) = (step.batches.len() == 1, step.batches.len());
        for i in 0..n {
            let batch = &step.batches[if back { n - 1 - i } else { i }];
            let (mut raw, mut d) = (Vec::with_capacity(batch.len()), 0isize);
            for Change(at, old, new) in batch {
                raw.push(if back {
                    (*at..*at + new.len(), old.as_str())
                } else {
                    let orig = at.wrapping_add_signed(-d);
                    d += new.len() as isize - old.len() as isize;
                    (orig..orig + old.len(), new.as_str())
                });
            }
            self.apply_raw(&raw, one);
        }
        if n > 1 {
            self.reindex();
        }
        let (sels, p) = if back { &step.before } else { &step.after };
        self.place(sels.clone(), *p);
        self.sealed = true;
        self.reveal_carets();
    }

    pub fn fold_range(&self, line: usize) -> Option<Range<usize>> {
        if !matches!(self.kinds.get(line), Some(LineKind::Heading(_))) {
            return None;
        }
        let i = self.headings.partition_point(|&(l, _)| l < line);
        let end = self.headings.get(i).filter(|&&(l, _)| l == line)?.1;
        (end > line + 1).then_some(line + 1..end)
    }

    pub fn toggle_fold(&mut self, line: usize) {
        let at = self.starts[line];
        if let Ok(pos) = self.folds.binary_search(&at) {
            self.folds.remove(pos);
        } else if let Some(r) = self.fold_range(line) {
            self.commit();
            self.folds.push(at);
            let (end, hid) = (self.line_range(line).end, self.line_span(r));
            let clamp = |p| {
                if hid.start <= p && p <= hid.end {
                    end
                } else {
                    p
                }
            };
            let sels = self
                .selections
                .iter()
                .map(|s| Selection::new(clamp(s.anchor), clamp(s.head)))
                .collect();
            self.place(sels, self.primary);
        }
        self.refold();
    }

    fn refold(&mut self) {
        let mut folds = std::mem::take(&mut self.folds);
        folds.sort_unstable();
        folds.dedup();
        let mut kept = Vec::with_capacity(folds.len());
        let mut ranges = Vec::<Range<usize>>::new();
        for at in folds {
            let line = self.line_of(at);
            if self.starts[line] == at
                && let Some(r) = self.fold_range(line)
            {
                kept.push(at);
                match ranges.last_mut() {
                    Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
                    _ => ranges.push(r),
                }
            }
        }
        let mut sum = 0usize;
        self.hidden.clear();
        self.hidden.reserve(ranges.len());
        for r in ranges {
            let len = r.len();
            self.hidden.push((r, sum));
            sum += len;
        }
        self.hidden_total = sum;
        self.folds = kept;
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
            let mut folds = std::mem::take(&mut self.folds);
            folds.retain(|&at| {
                !self
                    .fold_range(self.line_of(at))
                    .is_some_and(|r| hit.iter().any(|l| r.contains(l)))
            });
            self.folds = folds;
            self.refold();
        }
    }

    pub(crate) fn hidden_at(&self, line: usize) -> Option<&Range<usize>> {
        let i = self.hidden.partition_point(|(r, _)| r.end <= line);
        let (r, _) = self.hidden.get(i)?;
        (r.start <= line).then_some(r)
    }

    pub fn next_line(&self, line: usize) -> Option<usize> {
        let next = self.hidden_at(line + 1).map_or(line + 1, |r| r.end);
        (next < self.line_count()).then_some(next)
    }

    pub fn previous_line(&self, line: usize) -> Option<usize> {
        let prev = line.checked_sub(1)?;
        Some(self.hidden_at(prev).map_or(prev, |r| r.start - 1))
    }

    pub fn visible_index(&self, line: usize) -> usize {
        if self.hidden.is_empty() {
            return line;
        }
        let i = self.hidden.partition_point(|(r, _)| r.end <= line);
        let (before, inside) = match self.hidden.get(i) {
            Some((r, s)) => (*s, line.saturating_sub(r.start)),
            None => (self.hidden_total, 0),
        };
        line - before - inside
    }

    pub fn visible_line(&self, line: usize) -> usize {
        let k = self.hidden.partition_point(|(r, s)| r.start - s <= line);
        let skip = k
            .checked_sub(1)
            .map_or(0, |j| self.hidden[j].1 + self.hidden[j].0.len());
        (line + skip).min(self.last_line())
    }
}

fn shift_offsets(slice: &mut [usize], d: isize) {
    if d != 0 {
        for v in slice {
            *v = v.wrapping_add_signed(d);
        }
    }
}

fn try_coalesce_batch(step: &mut Step, text: &str, edits: &[Edit]) -> bool {
    let Some(prev) = step.batches.last_mut().filter(|p| p.len() == edits.len()) else {
        return false;
    };
    for j in 0..edits.len() {
        let (ps, pe, r) = (prev[j].0, prev[j].0 + prev[j].2.len(), &edits[j].0);
        if r.start > pe
            || ps > r.end
            || (j + 1 < edits.len() && pe.max(r.end) > prev[j + 1].0.min(edits[j + 1].0.start))
        {
            return false;
        }
    }
    let (mut d, mut byte_diff) = (0isize, 0isize);
    for (Change(p_at, p_old, p_new), (r, ins)) in prev.iter_mut().zip(edits) {
        let (ps, pe, prior) = (*p_at, *p_at + p_new.len(), p_old.len() + p_new.len());
        if r.start == pe && r.end == pe {
            p_new.push_str(ins);
        } else {
            let (us, ue) = (ps.min(r.start), pe.max(r.end));
            if us < ps || pe < ue {
                *p_old = format!("{}{p_old}{}", &text[us..ps], &text[pe..ue]);
            }
            let (pre, suf) = (r.start.saturating_sub(ps), pe.saturating_sub(r.end));
            if pre == 0 && suf == 0 {
                p_new.replace_range(.., ins);
            } else {
                *p_new = format!("{}{ins}{}", &p_new[..pre], &p_new[p_new.len() - suf..]);
            }
            *p_at = us;
        }
        *p_at = p_at.wrapping_add_signed(d);
        d += ins.len() as isize - r.len() as isize;
        byte_diff += (p_old.len() + p_new.len()) as isize - prior as isize;
    }
    step.bytes = step.bytes.saturating_add_signed(byte_diff);
    true
}

fn shift_cursor<'a>(edits: &'a [(Range<usize>, &'a str)]) -> impl FnMut(usize, bool) -> usize + 'a {
    let (mut i, mut delta) = (0, 0isize);
    move |at: usize, is_nonempty_end: bool| {
        while let Some((r, ins)) = edits.get(i).filter(|(r, _)| r.end < at) {
            delta += ins.len() as isize - r.len() as isize;
            i += 1;
        }
        if let Some((r, ins)) = edits.get(i)
            && at >= r.start
            && !(is_nonempty_end && at == r.start && r.is_empty())
        {
            return r.start.wrapping_add_signed(delta) + ins.len();
        }
        at.wrapping_add_signed(delta)
    }
}
