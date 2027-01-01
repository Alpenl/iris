//! Search inside one document. ASCII letters match in either case.
use super::{Kind, Model, Selection};
use std::ops::Range;

#[derive(Default)]
pub struct Find {
    query: String,
    matches: Vec<Range<usize>>,
}

impl Find {
    crate::getters! {
        pub fn query(&self) -> &str { &self.query }
        pub fn matches(&self) -> &[Range<usize>] { &self.matches }
    }
}

pub(super) fn occurrences(text: &str, query: &str, exact: bool) -> Vec<Range<usize>> {
    if query.is_empty() || query.len() > text.len() {
        return Vec::new();
    }
    let pat = query.as_bytes();
    let rpos = pat.iter().rposition(u8::is_ascii_alphabetic);
    let Some(anchor) = (!exact).then_some(rpos).flatten() else {
        return text
            .match_indices(query)
            .map(|(i, _)| i..i + pat.len())
            .collect();
    };
    const LO: u64 = 0x2020_2020_2020_2020;
    const ONE: u64 = 0x0101_0101_0101_0101;
    const HI: u64 = 0x8080_8080_8080_8080;
    let hay = text.as_bytes();
    let (qlen, limit, key) = (
        pat.len(),
        hay.len() - pat.len(),
        pat[anchor].to_ascii_lowercase(),
    );
    let g_ix = if anchor == 0 { qlen - 1 } else { 0 };
    let (g_key, g_or) = (
        pat[g_ix].to_ascii_lowercase(),
        if pat[g_ix].is_ascii_alphabetic() {
            LO
        } else {
            0
        },
    );
    let (mask_a, mask_g) = (u64::from_ne_bytes([key; 8]), u64::from_ne_bytes([g_key; 8]));
    let (mut found, mut at) = (Vec::new(), 0usize);
    while at + 8 <= limit + 1 {
        let wa = u64::from_le_bytes(hay[at + anchor..at + anchor + 8].try_into().unwrap());
        let wg = u64::from_le_bytes(hay[at + g_ix..at + g_ix + 8].try_into().unwrap());
        let (xa, xg) = ((wa | LO) ^ mask_a, (wg | g_or) ^ mask_g);
        let mut z = xa.wrapping_sub(ONE) & !xa & xg.wrapping_sub(ONE) & !xg & HI;
        if z == 0 {
            at += 8;
            continue;
        }
        let mut skip_to = at + 8;
        while z != 0 {
            let cand = at + (z.trailing_zeros() >> 3) as usize;
            if hay[cand..cand + qlen].eq_ignore_ascii_case(pat) {
                found.push(cand..cand + qlen);
                skip_to = (cand + qlen).max(at + 8);
                if cand + qlen >= at + 8 {
                    break;
                }
                z &= !0u64 << ((cand + qlen - at) * 8);
                continue;
            }
            z &= z - 1;
        }
        at = skip_to;
    }
    while at <= limit {
        if (hay[at + anchor] | 0x20) == key
            && (hay[at + g_ix] | (g_or as u8)) == g_key
            && hay[at..at + qlen].eq_ignore_ascii_case(pat)
        {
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
        let sel = vec![Selection::caret(range.start + text.len())];
        let ok = self.apply(vec![(range, text)], Some((sel, 0)), Kind::Other);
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
