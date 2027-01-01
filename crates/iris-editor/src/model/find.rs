//! Search inside one document. ASCII letters match in either case.
use super::{Kind, Model, Selection};
use std::ops::Range;

#[derive(Default)]
pub struct Find {
    query: String,
    matches: Vec<Range<usize>>,
}

impl Find {
    pub fn query(&self) -> &str {
        &self.query
    }
    pub fn matches(&self) -> &[Range<usize>] {
        &self.matches
    }
}

pub(super) fn occurrences(text: &str, query: &str, exact: bool) -> Vec<Range<usize>> {
    if query.is_empty() || query.len() > text.len() {
        return Vec::new();
    }
    if exact || !query.bytes().any(|b| b.is_ascii_alphabetic()) {
        return text
            .match_indices(query)
            .map(|(i, _)| i..i + query.len())
            .collect();
    }
    let (hay, pat) = (text.as_bytes(), query.as_bytes());
    let (qlen, first) = (pat.len(), pat[0].to_ascii_lowercase());
    let hit = |&b: &u8| {
        if first.is_ascii_lowercase() {
            (b | 0x20) == first
        } else {
            b == first
        }
    };
    let (mut found, mut at, limit) = (Vec::new(), 0, hay.len() - qlen);
    while at <= limit {
        let Some(off) = hay[at..=limit].iter().position(hit) else {
            break;
        };
        at += off;
        if hay[at..at + qlen].eq_ignore_ascii_case(pat) {
            found.push(at..at + qlen);
            at += qlen;
        } else {
            at += 1;
        }
    }
    found
}

impl Model {
    pub fn set_query(&mut self, query: &str) {
        if self.find.query != query {
            self.find.query.clear();
            self.find.query.push_str(query);
            self.search();
        }
    }

    pub(crate) fn search(&mut self) {
        if self.find.query.is_empty() {
            self.find.matches.clear();
        } else {
            self.find.matches = self.drop_unseen(occurrences(&self.text, &self.find.query, false));
        }
    }

    /// Incrementally refresh matches for a single-edit region `first_line..=end_line`.
    pub(super) fn search_region(&mut self, first_line: usize, end_line: usize, delta: isize) {
        if self.find.query.is_empty() {
            return;
        }
        if self.find.query.as_bytes().contains(&b'\n') {
            return self.search();
        }
        let start = self.starts[first_line];
        let new_end = self.line_range(end_line).end;
        let old_end = new_end.wrapping_add_signed(-delta);
        let lo = self.find.matches.partition_point(|m| m.start < start);
        let hi = self.find.matches.partition_point(|m| m.start <= old_end);
        let found = occurrences(&self.text[start..new_end], &self.find.query, false)
            .into_iter()
            .map(|r| r.start + start..r.end + start)
            .collect();
        let local = self.drop_unseen(found);
        let added = local.len();
        self.find.matches.splice(lo..hi, local);
        if delta != 0 {
            for m in &mut self.find.matches[lo + added..] {
                *m = m.start.wrapping_add_signed(delta)..m.end.wrapping_add_signed(delta);
            }
        }
    }

    /// Index of the match that is selected right now.
    pub fn current_match(&self) -> Option<usize> {
        let range = self.primary().range();
        let i = self.find.matches.partition_point(|m| m.start < range.start);
        (self.find.matches.get(i) == Some(&range)).then_some(i)
    }

    /// Select the next or previous match, wrapping at the ends.
    pub fn find_step(&mut self, back: bool, stay: bool) -> bool {
        let ms = &self.find.matches;
        if ms.is_empty() {
            return false;
        }
        let here = self.primary().range();
        let next = if back {
            let i = ms.partition_point(|m| m.end <= here.start);
            &ms[if i > 0 { i - 1 } else { ms.len() - 1 }]
        } else {
            let i = if stay {
                ms.partition_point(|m| m.start < here.start)
            } else {
                let j = ms.partition_point(|m| m.start < here.end);
                j + usize::from(ms.get(j) == Some(&here))
            };
            ms.get(i).unwrap_or(&ms[0])
        };
        self.select_one(Selection::from_range(next.clone()));
        true
    }

    /// Replace the selected match and move on, or select one first.
    pub fn replace_one(&mut self, with: &str) -> bool {
        let Some(index) = self.current_match() else {
            self.find_step(false, true);
            return true;
        };
        let (range, text) = (self.find.matches[index].clone(), self.clean(with));
        let end = range.start + text.len();
        let ok = self.apply(
            vec![(range, text)],
            Some((vec![Selection::caret(end)], 0)),
            Kind::Other,
        );
        if ok {
            self.find_step(false, true);
        }
        ok
    }

    pub fn replace_all(&mut self, with: &str) -> bool {
        let text = self.clean(with);
        let edits = self
            .find
            .matches
            .iter()
            .map(|r| (r.clone(), text.clone()))
            .collect();
        self.apply(edits, None, Kind::Other)
    }
}
