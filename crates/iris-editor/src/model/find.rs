//! Search inside one document. ASCII letters match in either case.
use super::{Edit, Kind, Model, Selection};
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
    let (text, query) = (text.as_bytes(), query.as_bytes());
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    let mut at = 0;
    while at + query.len() <= text.len() {
        let here = &text[at..at + query.len()];
        let same = if exact {
            here == query
        } else {
            here.eq_ignore_ascii_case(query)
        };
        if same {
            found.push(at..at + query.len());
            at += query.len();
        } else {
            at += 1;
        }
    }
    found
}

impl Model {
    pub fn set_query(&mut self, query: &str) {
        self.find.query = query.to_owned();
        self.search();
    }

    pub(super) fn search(&mut self) {
        self.find.matches = self.drop_unseen(occurrences(&self.text, &self.find.query, false));
    }

    /// Index of the match that is selected right now.
    pub fn current_match(&self) -> Option<usize> {
        let range = self.primary().range();
        self.find.matches.iter().position(|m| *m == range)
    }

    /// Select the next or previous match, wrapping at the ends. With `stay`,
    /// a match that starts at the caret counts.
    pub fn find_step(&mut self, back: bool, stay: bool) -> bool {
        let here = self.primary().range();
        let matches = &self.find.matches;
        let next = if back {
            matches
                .iter()
                .rev()
                .find(|m| m.end <= here.start)
                .or(matches.last())
        } else {
            matches
                .iter()
                .find(|m| {
                    if stay {
                        m.start >= here.start
                    } else {
                        m.start >= here.end && **m != here
                    }
                })
                .or(matches.first())
        };
        let Some(next) = next.cloned() else {
            return false;
        };
        self.select_one(Selection::new(next.start, next.end));
        true
    }

    /// Replace the selected match and move on, or select one first.
    pub fn replace_one(&mut self, with: &str) -> bool {
        let Some(index) = self.current_match() else {
            self.find_step(false, true);
            return true;
        };
        let range = self.find.matches[index].clone();
        let text = self.clean(with);
        if !self.apply(vec![Edit { range, text }], Kind::Other) {
            return false;
        }
        let end = self.primary().range().end;
        self.finish(vec![Selection::caret(end)], 0);
        self.find_step(false, true);
        true
    }

    pub fn replace_all(&mut self, with: &str) -> bool {
        let text = self.clean(with);
        let edits = self
            .find
            .matches
            .iter()
            .map(|range| Edit {
                range: range.clone(),
                text: text.clone(),
            })
            .collect();
        self.apply(edits, Kind::Other)
    }
}
