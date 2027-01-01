//! Bounded, linear-time Thompson NFA regular expression engine (immune to ReDoS).
use crate::error::{ScriptError, SourceSpan};

const MAX_PATTERN_BYTES: usize = 4096;
const MAX_NFA_STATES: usize = 2048;
const MAX_REPEAT_BOUND: usize = 256;
const MAX_REGEX_DEPTH: usize = 32;
const MAX_TOTAL_CLASS_ITEMS: usize = 4096;

#[derive(Clone, Debug)]
struct StartFilter {
    active: bool,
    ascii: [u64; 2],
    non_ascii: bool,
}

impl StartFilter {
    #[inline]
    fn allows_char(&self, ch: char) -> bool {
        !self.active
            || if ch.is_ascii() {
                let b = ch as u8;
                (self.ascii[(b >> 6) as usize] & (1u64 << (b & 63))) != 0
            } else {
                self.non_ascii
            }
    }
}

/// Reusable scratch buffers for repeated regex matches on the same string.
#[derive(Default)]
pub(crate) struct RegexScratch {
    cur: Vec<usize>,
    next: Vec<usize>,
    visited: Vec<u32>,
    eps_stack: Vec<usize>,
    epoch: u32,
}

impl RegexScratch {
    fn next_epoch(&mut self, state_count: usize) -> u32 {
        if self.visited.len() < state_count {
            self.visited.resize(state_count, 0);
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.visited[..state_count].fill(0);
            self.epoch = 1;
        }
        self.epoch
    }
}

/// Pre-indexed input text for repeated regex operations (`split`, `replace`, `match`).
pub(crate) enum RegexText<'a> {
    Ascii(&'a [u8]),
    Unicode {
        len: usize,
        chars: Vec<(usize, char)>,
    },
}

impl<'a> RegexText<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        if text.is_ascii() {
            Self::Ascii(text.as_bytes())
        } else {
            Self::Unicode {
                len: text.len(),
                chars: text.char_indices().collect(),
            }
        }
    }

    #[inline]
    fn char_len(&self) -> usize {
        match self {
            Self::Ascii(b) => b.len(),
            Self::Unicode { chars, .. } => chars.len(),
        }
    }

    #[inline]
    fn char_at(&self, idx: usize) -> char {
        match self {
            Self::Ascii(b) => b[idx] as char,
            Self::Unicode { chars, .. } => chars[idx].1,
        }
    }

    #[inline]
    fn byte_offset(&self, idx: usize) -> usize {
        match self {
            Self::Ascii(b) => idx.min(b.len()),
            Self::Unicode { len, chars } => chars.get(idx).map_or(*len, |&(b, _)| b),
        }
    }

    #[inline]
    fn index_from_byte(&self, start_byte: usize) -> usize {
        match self {
            Self::Ascii(b) => start_byte.min(b.len()),
            Self::Unicode { chars, .. } => chars.partition_point(|&(b, _)| b < start_byte),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CompiledRegex {
    pub pattern: String,
    pub flags: String,
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
    pub sticky: bool,
    anchored_start: bool,
    start_filter: StartFilter,
    states: Vec<State>,
    start: usize,
}

#[derive(Clone, Debug)]
enum State {
    Match,
    Split(usize, usize),
    Jump(usize),
    Char(Matcher, usize),
    AnchorStart(usize),
    AnchorEnd(usize),
    WordBoundary(bool, usize),
}

#[derive(Clone, Debug)]
enum Matcher {
    Any {
        dot_all: bool,
    },
    Exact(char),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

#[derive(Clone, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

impl Matcher {
    fn matches(&self, ch: char, ignore_case: bool) -> bool {
        match self {
            Self::Any { dot_all } => {
                *dot_all || !matches!(ch, '\n' | '\r' | '\u{2028}' | '\u{2029}')
            }
            Self::Exact(target) => char_eq(ch, *target, ignore_case),
            Self::Class { negated, items } => {
                let hit = items.iter().any(|item| match item {
                    ClassItem::Single(c) => char_eq(ch, *c, ignore_case),
                    ClassItem::Range(a, b) => {
                        (*a..=*b).contains(&ch)
                            || (ignore_case
                                && if ch.is_ascii() {
                                    (*a..=*b).contains(&ch.to_ascii_lowercase())
                                        || (*a..=*b).contains(&ch.to_ascii_uppercase())
                                } else {
                                    ch.to_lowercase().any(|c| (*a..=*b).contains(&c))
                                        || ch.to_uppercase().any(|c| (*a..=*b).contains(&c))
                                })
                    }
                    ClassItem::Digit(inv) => ch.is_ascii_digit() ^ *inv,
                    ClassItem::Word(inv) => (ch.is_ascii_alphanumeric() || ch == '_') ^ *inv,
                    ClassItem::Space(inv) => is_js_whitespace(ch) ^ *inv,
                });
                hit ^ *negated
            }
        }
    }
}

fn char_eq(a: char, b: char, ignore_case: bool) -> bool {
    if !ignore_case {
        a == b
    } else if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(&b)
    } else {
        a.to_lowercase().eq(b.to_lowercase()) || a.to_uppercase().eq(b.to_uppercase())
    }
}

fn is_word_char(ch: Option<char>) -> bool {
    ch.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_js_whitespace(ch: char) -> bool {
    matches!(
        ch,
        ' ' | '\t' | '\n' | '\r' | '\u{000B}' | '\u{000C}' | '\u{00A0}' | '\u{FEFF}'
    ) || ch.is_whitespace()
}

impl CompiledRegex {
    pub(crate) fn compile(
        pattern: &str,
        flags: &str,
        span: Option<SourceSpan>,
    ) -> Result<Self, ScriptError> {
        if pattern.len() > MAX_PATTERN_BYTES {
            return Err(ScriptError::runtime(
                "regular expression exceeds maximum length",
                span,
            ));
        }
        let mut seen = [false; 6];
        for ch in flags.chars() {
            let Some(idx) = "gimsuy".find(ch) else {
                return Err(ScriptError::runtime(
                    format!("unsupported regex flag `{ch}`"),
                    span,
                ));
            };
            if std::mem::replace(&mut seen[idx], true) {
                return Err(ScriptError::runtime(
                    format!("duplicate regex flag `{ch}`"),
                    span,
                ));
            }
        }
        let [global, ignore_case, multiline, dot_all, _, sticky] = seen;
        let mut parser = RegexParser {
            chars: pattern.chars().collect(),
            pos: 0,
            depth: 0,
            total_class_items: 0,
            dot_all,
            span,
            states: Vec::new(),
        };
        let frag = parser.parse_alternation()?;
        if parser.pos < parser.chars.len() {
            return Err(ScriptError::runtime(
                "unexpected `)` in regular expression",
                span,
            ));
        }
        let match_id = parser.push_state(State::Match)?;
        parser.patch(frag.exits, match_id);
        let anchored_start = !multiline && is_strictly_start_anchored(&parser.states, frag.start);
        let start_filter = build_start_filter(&parser.states, frag.start, ignore_case);
        Ok(Self {
            pattern: pattern.to_owned(),
            flags: flags.to_owned(),
            global,
            ignore_case,
            multiline,
            dot_all,
            sticky,
            anchored_start,
            start_filter,
            states: parser.states,
            start: frag.start,
        })
    }

    /// Conservative heap footprint estimate for VM memory accounting.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let class_bytes: usize = self
            .states
            .iter()
            .map(|s| match s {
                State::Char(Matcher::Class { items, .. }, _) => {
                    items.len().saturating_mul(std::mem::size_of::<ClassItem>())
                }
                _ => 0,
            })
            .sum();
        std::mem::size_of::<Self>()
            .saturating_add(self.pattern.len())
            .saturating_add(self.flags.len())
            .saturating_add(
                self.states
                    .len()
                    .saturating_mul(std::mem::size_of::<State>()),
            )
            .saturating_add(class_bytes)
    }

    pub(crate) fn find_from(
        &self,
        text: &str,
        start_byte: usize,
        burn_step: impl FnMut() -> Result<(), ScriptError>,
    ) -> Result<Option<(usize, usize)>, ScriptError> {
        self.find_in_mode(
            &RegexText::new(text),
            start_byte,
            self.sticky,
            &mut RegexScratch::default(),
            burn_step,
        )
    }

    pub(crate) fn find_in(
        &self,
        text: &RegexText<'_>,
        start_byte: usize,
        scratch: &mut RegexScratch,
        burn_step: impl FnMut() -> Result<(), ScriptError>,
    ) -> Result<Option<(usize, usize)>, ScriptError> {
        self.find_in_mode(text, start_byte, self.sticky, scratch, burn_step)
    }

    pub(crate) fn find_in_unsticky(
        &self,
        text: &RegexText<'_>,
        start_byte: usize,
        scratch: &mut RegexScratch,
        burn_step: impl FnMut() -> Result<(), ScriptError>,
    ) -> Result<Option<(usize, usize)>, ScriptError> {
        self.find_in_mode(text, start_byte, false, scratch, burn_step)
    }

    fn find_in_mode(
        &self,
        text: &RegexText<'_>,
        start_byte: usize,
        sticky: bool,
        scratch: &mut RegexScratch,
        mut burn_step: impl FnMut() -> Result<(), ScriptError>,
    ) -> Result<Option<(usize, usize)>, ScriptError> {
        let (char_len, start_idx, state_count) = (
            text.char_len(),
            text.index_from_byte(start_byte),
            self.states.len(),
        );
        let end_candidate = if sticky {
            start_idx.min(char_len)
        } else if self.anchored_start {
            if start_idx > 0 {
                return Ok(None);
            }
            0
        } else {
            char_len
        };

        let mut skipped = 0usize;
        for candidate in start_idx..=end_candidate {
            if self.start_filter.active {
                if candidate == char_len {
                    break;
                }
                if !self.start_filter.allows_char(text.char_at(candidate)) {
                    skipped += 1;
                    if (skipped & 63) == 0 {
                        burn_step()?;
                    }
                    continue;
                }
            }
            burn_step()?;
            scratch.cur.clear();
            let epoch = scratch.next_epoch(state_count);
            self.add_epsilon(self.start, text, candidate, false, scratch, epoch);
            let mut best_end = scratch
                .cur
                .iter()
                .any(|&s| matches!(self.states[s], State::Match))
                .then_some(candidate);
            for idx in candidate..char_len {
                if scratch.cur.is_empty() {
                    break;
                }
                burn_step()?;
                let ch = text.char_at(idx);
                scratch.next.clear();
                let epoch = scratch.next_epoch(state_count);
                for i in 0..scratch.cur.len() {
                    if let State::Char(ref matcher, next) = self.states[scratch.cur[i]]
                        && matcher.matches(ch, self.ignore_case)
                    {
                        self.add_epsilon(next, text, idx + 1, true, scratch, epoch);
                    }
                }
                std::mem::swap(&mut scratch.cur, &mut scratch.next);
                if scratch
                    .cur
                    .iter()
                    .any(|&s| matches!(self.states[s], State::Match))
                {
                    best_end = Some(idx + 1);
                }
            }
            if let Some(end_idx) = best_end {
                return Ok(Some((
                    text.byte_offset(candidate),
                    text.byte_offset(end_idx),
                )));
            }
        }
        Ok(None)
    }

    fn add_epsilon(
        &self,
        initial: usize,
        text: &RegexText<'_>,
        pos: usize,
        to_next: bool,
        scratch: &mut RegexScratch,
        epoch: u32,
    ) {
        let len = text.char_len();
        let out = if to_next {
            &mut scratch.next
        } else {
            &mut scratch.cur
        };
        scratch.eps_stack.clear();
        scratch.eps_stack.push(initial);
        while let Some(id) = scratch.eps_stack.pop() {
            if std::mem::replace(&mut scratch.visited[id], epoch) == epoch {
                continue;
            }
            match self.states[id] {
                State::Jump(next) => scratch.eps_stack.push(next),
                State::Split(a, b) => {
                    scratch.eps_stack.push(b);
                    scratch.eps_stack.push(a);
                }
                State::AnchorStart(next)
                    if pos == 0
                        || (self.multiline
                            && pos > 0
                            && matches!(text.char_at(pos - 1), '\n' | '\r')) =>
                {
                    scratch.eps_stack.push(next);
                }
                State::AnchorEnd(next)
                    if pos == len
                        || (self.multiline && matches!(text.char_at(pos), '\n' | '\r')) =>
                {
                    scratch.eps_stack.push(next);
                }
                State::WordBoundary(negated, next) => {
                    let prev = (pos > 0).then(|| text.char_at(pos - 1));
                    let curr = (pos < len).then(|| text.char_at(pos));
                    if (is_word_char(prev) != is_word_char(curr)) ^ negated {
                        scratch.eps_stack.push(next);
                    }
                }
                State::AnchorStart(_) | State::AnchorEnd(_) => {}
                State::Char(_, _) | State::Match => out.push(id),
            }
        }
    }
}

fn is_strictly_start_anchored(states: &[State], start: usize) -> bool {
    let (mut visited, mut stack, mut saw_anchor) = (vec![false; states.len()], vec![start], false);
    while let Some(id) = stack.pop() {
        if std::mem::replace(&mut visited[id], true) {
            continue;
        }
        match states[id] {
            State::Jump(next) => stack.push(next),
            State::Split(a, b) => stack.extend([b, a]),
            State::AnchorStart(_) => saw_anchor = true,
            _ => return false,
        }
    }
    saw_anchor
}

fn build_start_filter(states: &[State], start: usize, ignore_case: bool) -> StartFilter {
    let (mut visited, mut stack) = (vec![false; states.len()], vec![start]);
    let (mut ascii, mut non_ascii, mut saw_char) = ([0u64; 2], false, false);
    while let Some(id) = stack.pop() {
        if std::mem::replace(&mut visited[id], true) {
            continue;
        }
        match &states[id] {
            State::Jump(next) | State::AnchorStart(next) | State::WordBoundary(_, next) => {
                stack.push(*next);
            }
            State::Split(a, b) => stack.extend([*b, *a]),
            State::Match | State::AnchorEnd(_) => {
                return StartFilter {
                    active: false,
                    ascii: [u64::MAX; 2],
                    non_ascii: true,
                };
            }
            State::Char(matcher, _) => {
                saw_char = true;
                for b in 0u8..128 {
                    if matcher.matches(b as char, ignore_case) {
                        ascii[(b >> 6) as usize] |= 1u64 << (b & 63);
                    }
                }
                non_ascii = non_ascii || matcher_allows_non_ascii(matcher, ignore_case);
            }
        }
    }
    StartFilter {
        active: saw_char,
        ascii,
        non_ascii,
    }
}

fn matcher_allows_non_ascii(matcher: &Matcher, ignore_case: bool) -> bool {
    match matcher {
        Matcher::Any { .. } => true,
        Matcher::Exact(c) => !c.is_ascii() || (ignore_case && c.is_ascii_alphabetic()),
        Matcher::Class { negated, items } => {
            *negated
                || items.iter().any(|item| match item {
                    ClassItem::Single(c) => {
                        !c.is_ascii() || (ignore_case && c.is_ascii_alphabetic())
                    }
                    ClassItem::Range(a, b) => {
                        !b.is_ascii() || (ignore_case && *a <= 'z' && *b >= 'A')
                    }
                    ClassItem::Digit(inv) | ClassItem::Word(inv) => *inv,
                    ClassItem::Space(_) => true,
                })
        }
    }
}

struct Frag {
    start: usize,
    exits: Vec<(usize, ExitSlot)>,
}

#[derive(Clone, Copy)]
enum ExitSlot {
    Single,
    SplitRight,
}

struct RegexParser {
    chars: Vec<char>,
    pos: usize,
    depth: usize,
    total_class_items: usize,
    dot_all: bool,
    span: Option<SourceSpan>,
    states: Vec<State>,
}

impl RegexParser {
    fn err(&self, message: impl Into<String>) -> ScriptError {
        ScriptError::runtime(message, self.span)
    }

    fn charge_class_item(&mut self) -> Result<(), ScriptError> {
        self.total_class_items = self.total_class_items.saturating_add(1);
        if self.total_class_items > MAX_TOTAL_CLASS_ITEMS {
            return Err(self.err("regular expression character class exceeds complexity bound"));
        }
        Ok(())
    }

    fn push_state(&mut self, state: State) -> Result<usize, ScriptError> {
        if self.states.len() >= MAX_NFA_STATES {
            return Err(self.err("regular expression is too complex"));
        }
        let id = self.states.len();
        self.states.push(state);
        Ok(id)
    }

    fn patch(&mut self, exits: Vec<(usize, ExitSlot)>, target: usize) {
        for (id, slot) in exits {
            match (&mut self.states[id], slot) {
                (
                    State::Jump(dst)
                    | State::Char(_, dst)
                    | State::AnchorStart(dst)
                    | State::AnchorEnd(dst)
                    | State::WordBoundary(_, dst),
                    ExitSlot::Single,
                ) => *dst = target,
                (State::Split(_, right), ExitSlot::SplitRight) => *right = target,
                _ => {}
            }
        }
    }

    fn single_frag(&mut self, state: State) -> Result<Frag, ScriptError> {
        let id = self.push_state(state)?;
        Ok(Frag {
            start: id,
            exits: vec![(id, ExitSlot::Single)],
        })
    }

    fn concat_frags(&mut self, parts: Vec<Frag>) -> Result<Frag, ScriptError> {
        let mut iter = parts.into_iter();
        let Some(mut acc) = iter.next() else {
            return self.single_frag(State::Jump(0));
        };
        for next in iter {
            self.patch(acc.exits, next.start);
            acc.exits = next.exits;
        }
        Ok(acc)
    }

    fn wrap_optional(&mut self, mut frag: Frag) -> Result<Frag, ScriptError> {
        let split = self.push_state(State::Split(frag.start, 0))?;
        frag.exits.push((split, ExitSlot::SplitRight));
        Ok(Frag {
            start: split,
            exits: frag.exits,
        })
    }

    fn wrap_star(&mut self, frag: Frag, one_or_more: bool) -> Result<Frag, ScriptError> {
        let split = self.push_state(State::Split(frag.start, 0))?;
        self.patch(frag.exits, split);
        Ok(Frag {
            start: if one_or_more { frag.start } else { split },
            exits: vec![(split, ExitSlot::SplitRight)],
        })
    }

    fn parse_alternation(&mut self) -> Result<Frag, ScriptError> {
        let mut left = self.parse_concat()?;
        while self.peek() == Some('|') {
            self.pos += 1;
            let right = self.parse_concat()?;
            let split = self.push_state(State::Split(left.start, right.start))?;
            left.exits.extend(right.exits);
            left.start = split;
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> Result<Frag, ScriptError> {
        let mut parts = Vec::new();
        while self.peek().is_some_and(|ch| !matches!(ch, ')' | '|')) {
            parts.push(self.parse_quantified()?);
        }
        self.concat_frags(parts)
    }

    fn parse_quantified(&mut self) -> Result<Frag, ScriptError> {
        let atom_start = self.pos;
        let frag = self.parse_atom()?;
        match self.peek() {
            Some(q @ ('*' | '+' | '?')) => {
                self.pos += 1 + usize::from(self.chars.get(self.pos + 1) == Some(&'?'));
                match q {
                    '*' => self.wrap_star(frag, false),
                    '+' => self.wrap_star(frag, true),
                    _ => self.wrap_optional(frag),
                }
            }
            Some('{') => {
                let Some((min, max)) = self.try_parse_brace_quantifier()? else {
                    return Ok(frag);
                };
                self.pos += usize::from(self.peek() == Some('?'));
                let saved_pos = self.pos;
                let mut pieces = Vec::new();
                if min > 0 {
                    pieces.push(frag);
                    for _ in 1..min {
                        pieces.push(self.reparse_atom(atom_start)?);
                    }
                }
                match max {
                    Some(hi) => {
                        for _ in min..hi {
                            let opt = self.reparse_atom(atom_start)?;
                            pieces.push(self.wrap_optional(opt)?);
                        }
                    }
                    None => {
                        let rep = self.reparse_atom(atom_start)?;
                        pieces.push(self.wrap_star(rep, false)?);
                    }
                }
                self.pos = saved_pos;
                self.concat_frags(pieces)
            }
            _ => Ok(frag),
        }
    }

    fn reparse_atom(&mut self, start: usize) -> Result<Frag, ScriptError> {
        let saved = std::mem::replace(&mut self.pos, start);
        let frag = self.parse_atom()?;
        self.pos = saved;
        Ok(frag)
    }

    fn try_parse_brace_quantifier(
        &mut self,
    ) -> Result<Option<(usize, Option<usize>)>, ScriptError> {
        let saved = self.pos;
        self.pos += 1;
        let Some(min) = self.read_uint() else {
            self.pos = saved;
            return Ok(None);
        };
        if min > MAX_REPEAT_BOUND {
            return Err(self.err("regex quantifier exceeds bound"));
        }
        let max = if self.peek() == Some(',') {
            self.pos += 1;
            if self.peek() == Some('}') {
                None
            } else if let Some(hi) = self.read_uint() {
                if hi < min || hi > MAX_REPEAT_BOUND {
                    return Err(self.err("invalid regex quantifier range"));
                }
                Some(hi)
            } else {
                self.pos = saved;
                return Ok(None);
            }
        } else {
            Some(min)
        };
        if self.peek() != Some('}') {
            self.pos = saved;
            return Ok(None);
        }
        self.pos += 1;
        Ok(Some((min, max)))
    }

    fn read_uint(&mut self) -> Option<usize> {
        let (start, mut val) = (self.pos, 0usize);
        while let Some(d) = self.peek().and_then(|c| c.to_digit(10)) {
            val = val.saturating_mul(10).saturating_add(d as usize);
            self.pos += 1;
        }
        (self.pos > start).then_some(val)
    }

    fn parse_atom(&mut self) -> Result<Frag, ScriptError> {
        let ch = self
            .next()
            .ok_or_else(|| self.err("unexpected end of regular expression"))?;
        match ch {
            '.' => self.single_frag(State::Char(
                Matcher::Any {
                    dot_all: self.dot_all,
                },
                0,
            )),
            '^' => self.single_frag(State::AnchorStart(0)),
            '$' => self.single_frag(State::AnchorEnd(0)),
            '(' => {
                self.depth += 1;
                if self.depth > MAX_REGEX_DEPTH {
                    return Err(self.err("regular expression nesting depth exceeded"));
                }
                if self.peek() == Some('?') {
                    self.pos += 1;
                    if self.next() != Some(':') {
                        return Err(
                            self.err("unsupported regex group modifier (only `(?:...)` supported)")
                        );
                    }
                }
                let inner = self.parse_alternation()?;
                if self.next() != Some(')') {
                    return Err(self.err("unclosed `(` in regular expression"));
                }
                self.depth -= 1;
                Ok(inner)
            }
            '[' => self.parse_class(),
            '\\' => self.parse_escape_atom(),
            '*' | '+' | '?' => Err(self.err(format!("nothing to repeat before `{ch}`"))),
            other => self.single_frag(State::Char(Matcher::Exact(other), 0)),
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Frag, ScriptError> {
        let ch = self
            .next()
            .ok_or_else(|| self.err("trailing `\\` in regular expression"))?;
        let state = match ch {
            'b' => State::WordBoundary(false, 0),
            'B' => State::WordBoundary(true, 0),
            _ => match shorthand_class(ch) {
                Some(item) => {
                    self.charge_class_item()?;
                    State::Char(
                        Matcher::Class {
                            negated: false,
                            items: vec![item],
                        },
                        0,
                    )
                }
                None => State::Char(Matcher::Exact(self.decode_char_escape(ch)?), 0),
            },
        };
        self.single_frag(state)
    }

    fn decode_char_escape(&mut self, ch: char) -> Result<char, ScriptError> {
        Ok(match ch {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'f' => '\u{000C}',
            'v' => '\u{000B}',
            '0' => '\0',
            'x' => self.read_hex_char(2)?,
            'u' => self.read_hex_char(4)?,
            other => other,
        })
    }

    fn read_hex_char(&mut self, digits: usize) -> Result<char, ScriptError> {
        let mut val = 0u32;
        for _ in 0..digits {
            let c = self
                .next()
                .ok_or_else(|| self.err("incomplete hex escape in regular expression"))?;
            let d = c
                .to_digit(16)
                .ok_or_else(|| self.err("invalid hex escape in regular expression"))?;
            val = (val << 4) | d;
        }
        char::from_u32(val).ok_or_else(|| self.err("invalid Unicode scalar in regular expression"))
    }

    fn parse_class(&mut self) -> Result<Frag, ScriptError> {
        let negated = self.peek() == Some('^');
        self.pos += usize::from(negated);
        let mut items = Vec::new();
        while let Some(ch) = self.next() {
            if ch == ']' {
                return self.single_frag(State::Char(Matcher::Class { negated, items }, 0));
            }
            let item = self.parse_class_atom(ch)?;
            if let ClassItem::Single(start_ch) = item
                && self.peek() == Some('-')
                && self.chars.get(self.pos + 1).is_some_and(|&c| c != ']')
            {
                self.pos += 1;
                let end_raw = self
                    .next()
                    .ok_or_else(|| self.err("unclosed character class"))?;
                let ClassItem::Single(end_ch) = self.parse_class_atom(end_raw)? else {
                    return Err(self.err("invalid range in character class"));
                };
                if start_ch > end_ch {
                    return Err(self.err("out-of-order range in character class"));
                }
                self.charge_class_item()?;
                items.push(ClassItem::Range(start_ch, end_ch));
            } else {
                self.charge_class_item()?;
                items.push(item);
            }
        }
        Err(self.err("unclosed `[` in regular expression"))
    }

    fn parse_class_atom(&mut self, ch: char) -> Result<ClassItem, ScriptError> {
        if ch != '\\' {
            return Ok(ClassItem::Single(ch));
        }
        let esc = self
            .next()
            .ok_or_else(|| self.err("trailing `\\` in character class"))?;
        Ok(match shorthand_class(esc) {
            Some(item) => item,
            None => ClassItem::Single(self.decode_char_escape(esc)?),
        })
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.chars.get(self.pos).copied()?;
        self.pos += 1;
        Some(ch)
    }
}

fn shorthand_class(ch: char) -> Option<ClassItem> {
    Some(match ch {
        'd' => ClassItem::Digit(false),
        'D' => ClassItem::Digit(true),
        'w' => ClassItem::Word(false),
        'W' => ClassItem::Word(true),
        's' => ClassItem::Space(false),
        'S' => ClassItem::Space(true),
        _ => return None,
    })
}
