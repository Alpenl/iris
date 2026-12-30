//! Bounded, linear-time Thompson NFA regular expression engine (immune to ReDoS).
use crate::error::{ScriptError, SourceSpan};

const MAX_PATTERN_BYTES: usize = 4096;
const MAX_NFA_STATES: usize = 2048;
const MAX_REPEAT_BOUND: usize = 256;
const MAX_REGEX_DEPTH: usize = 32;
const MAX_TOTAL_CLASS_ITEMS: usize = 4096;

#[derive(Clone, Debug)]
pub(crate) struct CompiledRegex {
    pub pattern: String,
    pub flags: String,
    pub global: bool,
    pub ignore_case: bool,
    pub multiline: bool,
    pub dot_all: bool,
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
                        if ignore_case {
                            let cl = ch.to_ascii_lowercase();
                            let al = a.to_ascii_lowercase();
                            let bl = b.to_ascii_lowercase();
                            (al..=bl).contains(&cl)
                        } else {
                            (*a..=*b).contains(&ch)
                        }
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
        a.to_lowercase().eq(b.to_lowercase())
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
            return Err(ScriptError::Runtime {
                message: "regular expression exceeds maximum length".into(),
                span,
            });
        }
        let mut global = false;
        let mut ignore_case = false;
        let mut multiline = false;
        let mut dot_all = false;
        let mut seen = [false; 6];
        for ch in flags.chars() {
            let idx = match ch {
                'g' => {
                    global = true;
                    0
                }
                'i' => {
                    ignore_case = true;
                    1
                }
                'm' => {
                    multiline = true;
                    2
                }
                's' => {
                    dot_all = true;
                    3
                }
                'u' => 4,
                'y' => 5,
                _ => {
                    return Err(ScriptError::Runtime {
                        message: format!("unsupported regex flag `{ch}`"),
                        span,
                    });
                }
            };
            if seen[idx] {
                return Err(ScriptError::Runtime {
                    message: format!("duplicate regex flag `{ch}`"),
                    span,
                });
            }
            seen[idx] = true;
        }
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
            return Err(ScriptError::Runtime {
                message: "unexpected `)` in regular expression".into(),
                span,
            });
        }
        let match_id = parser.push_state(State::Match)?;
        parser.patch(frag.exits, match_id);
        Ok(Self {
            pattern: pattern.to_owned(),
            flags: flags.to_owned(),
            global,
            ignore_case,
            multiline,
            dot_all,
            states: parser.states,
            start: frag.start,
        })
    }

    /// Conservative heap footprint estimate for VM memory accounting.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let class_bytes: usize = self
            .states
            .iter()
            .map(|state| match state {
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

    /// Find the leftmost-longest match starting at or after `start_byte`, burning fuel.
    pub(crate) fn find_from(
        &self,
        text: &str,
        start_byte: usize,
        mut burn_step: impl FnMut() -> Result<(), ScriptError>,
    ) -> Result<Option<(usize, usize)>, ScriptError> {
        let chars: Vec<(usize, char)> = text.char_indices().collect();
        let start_idx = chars
            .iter()
            .position(|&(b, _)| b >= start_byte)
            .unwrap_or(chars.len());
        let mut cur_states = Vec::new();
        let mut next_states = Vec::new();
        let mut visited = vec![0u32; self.states.len()];
        let mut epoch = 0u32;

        for candidate in start_idx..=chars.len() {
            burn_step()?;
            cur_states.clear();
            epoch = epoch.wrapping_add(1);
            if epoch == 0 {
                visited.fill(0);
                epoch = 1;
            }
            self.add_epsilon(
                self.start,
                &chars,
                candidate,
                &mut cur_states,
                &mut visited,
                epoch,
            );
            let mut best_end: Option<usize> = None;
            if cur_states
                .iter()
                .any(|&s| matches!(self.states[s], State::Match))
            {
                best_end = Some(candidate);
            }
            for idx in candidate..chars.len() {
                if cur_states.is_empty() {
                    break;
                }
                burn_step()?;
                let ch = chars[idx].1;
                next_states.clear();
                epoch = epoch.wrapping_add(1);
                if epoch == 0 {
                    visited.fill(0);
                    epoch = 1;
                }
                for &s in &cur_states {
                    if let State::Char(ref matcher, next) = self.states[s]
                        && matcher.matches(ch, self.ignore_case)
                    {
                        self.add_epsilon(
                            next,
                            &chars,
                            idx + 1,
                            &mut next_states,
                            &mut visited,
                            epoch,
                        );
                    }
                }
                std::mem::swap(&mut cur_states, &mut next_states);
                if cur_states
                    .iter()
                    .any(|&s| matches!(self.states[s], State::Match))
                {
                    best_end = Some(idx + 1);
                }
            }
            if let Some(end_idx) = best_end {
                let s_byte = chars.get(candidate).map_or(text.len(), |&(b, _)| b);
                let e_byte = chars.get(end_idx).map_or(text.len(), |&(b, _)| b);
                return Ok(Some((s_byte, e_byte)));
            }
        }
        Ok(None)
    }

    fn add_epsilon(
        &self,
        initial: usize,
        chars: &[(usize, char)],
        pos: usize,
        out: &mut Vec<usize>,
        visited: &mut [u32],
        epoch: u32,
    ) {
        let mut stack = vec![initial];
        while let Some(id) = stack.pop() {
            if visited[id] == epoch {
                continue;
            }
            visited[id] = epoch;
            match self.states[id] {
                State::Jump(next) => stack.push(next),
                State::Split(a, b) => {
                    stack.push(b);
                    stack.push(a);
                }
                State::AnchorStart(next) => {
                    let at_start = pos == 0
                        || (self.multiline && pos > 0 && matches!(chars[pos - 1].1, '\n' | '\r'));
                    if at_start {
                        stack.push(next);
                    }
                }
                State::AnchorEnd(next) => {
                    let at_end = pos == chars.len()
                        || (self.multiline && matches!(chars[pos].1, '\n' | '\r'));
                    if at_end {
                        stack.push(next);
                    }
                }
                State::WordBoundary(negated, next) => {
                    let prev = if pos > 0 {
                        Some(chars[pos - 1].1)
                    } else {
                        None
                    };
                    let curr = chars.get(pos).map(|&(_, c)| c);
                    let is_boundary = is_word_char(prev) != is_word_char(curr);
                    if is_boundary ^ negated {
                        stack.push(next);
                    }
                }
                State::Char(_, _) | State::Match => out.push(id),
            }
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
        ScriptError::Runtime {
            message: message.into(),
            span: self.span,
        }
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
                (State::Jump(dst), ExitSlot::Single)
                | (State::Char(_, dst), ExitSlot::Single)
                | (State::AnchorStart(dst), ExitSlot::Single)
                | (State::AnchorEnd(dst), ExitSlot::Single)
                | (State::WordBoundary(_, dst), ExitSlot::Single) => *dst = target,
                (State::Split(_, right), ExitSlot::SplitRight) => *right = target,
                _ => {}
            }
        }
    }

    fn empty_frag(&mut self) -> Result<Frag, ScriptError> {
        let id = self.push_state(State::Jump(0))?;
        Ok(Frag {
            start: id,
            exits: vec![(id, ExitSlot::Single)],
        })
    }

    fn parse_alternation(&mut self) -> Result<Frag, ScriptError> {
        let mut left = self.parse_concat()?;
        while self.peek() == Some('|') {
            self.pos += 1;
            let right = self.parse_concat()?;
            let split = self.push_state(State::Split(left.start, right.start))?;
            let mut exits = left.exits;
            exits.extend(right.exits);
            left = Frag {
                start: split,
                exits,
            };
        }
        Ok(left)
    }

    fn parse_concat(&mut self) -> Result<Frag, ScriptError> {
        let mut parts = Vec::new();
        while let Some(ch) = self.peek() {
            if matches!(ch, ')' | '|') {
                break;
            }
            parts.push(self.parse_quantified()?);
        }
        if parts.is_empty() {
            return self.empty_frag();
        }
        let mut iter = parts.into_iter();
        let mut acc = iter.next().unwrap();
        for next in iter {
            self.patch(acc.exits, next.start);
            acc.exits = next.exits;
        }
        Ok(acc)
    }

    fn parse_quantified(&mut self) -> Result<Frag, ScriptError> {
        let atom_start = self.pos;
        let frag = self.parse_atom()?;
        let atom_end = self.pos;
        let Some(q) = self.peek() else {
            return Ok(frag);
        };
        match q {
            '*' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let split = self.push_state(State::Split(frag.start, 0))?;
                self.patch(frag.exits, split);
                Ok(Frag {
                    start: split,
                    exits: vec![(split, ExitSlot::SplitRight)],
                })
            }
            '+' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let split = self.push_state(State::Split(frag.start, 0))?;
                self.patch(frag.exits, split);
                Ok(Frag {
                    start: frag.start,
                    exits: vec![(split, ExitSlot::SplitRight)],
                })
            }
            '?' => {
                self.pos += 1;
                if self.peek() == Some('?') {
                    self.pos += 1;
                }
                let split = self.push_state(State::Split(frag.start, 0))?;
                let mut exits = frag.exits;
                exits.push((split, ExitSlot::SplitRight));
                Ok(Frag {
                    start: split,
                    exits,
                })
            }
            '{' => {
                if let Some((min, max)) = self.try_parse_brace_quantifier()? {
                    if self.peek() == Some('?') {
                        self.pos += 1;
                    }
                    let saved_pos = self.pos;
                    let mut pieces = Vec::new();
                    if min > 0 {
                        pieces.push(frag);
                        for _ in 1..min {
                            pieces.push(self.reparse_atom(atom_start, atom_end)?);
                        }
                    } else {
                        // Drop initial fragment; min == 0 means optional occurrences only.
                        let _ = frag;
                    }
                    match max {
                        Some(hi) => {
                            for _ in min..hi {
                                let opt = self.reparse_atom(atom_start, atom_end)?;
                                let split = self.push_state(State::Split(opt.start, 0))?;
                                let mut exits = opt.exits;
                                exits.push((split, ExitSlot::SplitRight));
                                pieces.push(Frag {
                                    start: split,
                                    exits,
                                });
                            }
                        }
                        None => {
                            let rep = self.reparse_atom(atom_start, atom_end)?;
                            let split = self.push_state(State::Split(rep.start, 0))?;
                            self.patch(rep.exits, split);
                            pieces.push(Frag {
                                start: split,
                                exits: vec![(split, ExitSlot::SplitRight)],
                            });
                        }
                    }
                    self.pos = saved_pos;
                    if pieces.is_empty() {
                        return self.empty_frag();
                    }
                    let mut iter = pieces.into_iter();
                    let mut acc = iter.next().unwrap();
                    for next in iter {
                        self.patch(acc.exits, next.start);
                        acc.exits = next.exits;
                    }
                    Ok(acc)
                } else {
                    Ok(frag)
                }
            }
            _ => Ok(frag),
        }
    }

    fn reparse_atom(&mut self, start: usize, end: usize) -> Result<Frag, ScriptError> {
        let saved = self.pos;
        self.pos = start;
        let frag = self.parse_atom()?;
        debug_assert_eq!(self.pos, end);
        self.pos = saved;
        Ok(frag)
    }

    fn try_parse_brace_quantifier(
        &mut self,
    ) -> Result<Option<(usize, Option<usize>)>, ScriptError> {
        let saved = self.pos;
        self.pos += 1; // '{'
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
        let start = self.pos;
        let mut val = 0usize;
        while let Some(c) = self.peek() {
            if let Some(d) = c.to_digit(10) {
                val = val.saturating_mul(10).saturating_add(d as usize);
                self.pos += 1;
            } else {
                break;
            }
        }
        (self.pos > start).then_some(val)
    }

    fn parse_atom(&mut self) -> Result<Frag, ScriptError> {
        let Some(ch) = self.next() else {
            return Err(self.err("unexpected end of regular expression"));
        };
        match ch {
            '.' => {
                let id = self.push_state(State::Char(
                    Matcher::Any {
                        dot_all: self.dot_all,
                    },
                    0,
                ))?;
                Ok(Frag {
                    start: id,
                    exits: vec![(id, ExitSlot::Single)],
                })
            }
            '^' => {
                let id = self.push_state(State::AnchorStart(0))?;
                Ok(Frag {
                    start: id,
                    exits: vec![(id, ExitSlot::Single)],
                })
            }
            '$' => {
                let id = self.push_state(State::AnchorEnd(0))?;
                Ok(Frag {
                    start: id,
                    exits: vec![(id, ExitSlot::Single)],
                })
            }
            '(' => {
                self.depth += 1;
                if self.depth > MAX_REGEX_DEPTH {
                    return Err(self.err("regular expression nesting depth exceeded"));
                }
                if self.peek() == Some('?') {
                    self.pos += 1;
                    match self.next() {
                        Some(':') => {}
                        _ => {
                            return Err(self.err(
                                "unsupported regex group modifier (only `(?:...)` supported)",
                            ));
                        }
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
            other => {
                let id = self.push_state(State::Char(Matcher::Exact(other), 0))?;
                Ok(Frag {
                    start: id,
                    exits: vec![(id, ExitSlot::Single)],
                })
            }
        }
    }

    fn parse_escape_atom(&mut self) -> Result<Frag, ScriptError> {
        let Some(ch) = self.next() else {
            return Err(self.err("trailing `\\` in regular expression"));
        };
        let state = match ch {
            'd' => {
                self.charge_class_item()?;
                State::Char(
                    Matcher::Class {
                        negated: false,
                        items: vec![ClassItem::Digit(false)],
                    },
                    0,
                )
            }
            'D' => {
                self.charge_class_item()?;
                State::Char(
                    Matcher::Class {
                        negated: false,
                        items: vec![ClassItem::Digit(true)],
                    },
                    0,
                )
            }
            'w' => {
                self.charge_class_item()?;
                State::Char(
                    Matcher::Class {
                        negated: false,
                        items: vec![ClassItem::Word(false)],
                    },
                    0,
                )
            }
            'W' => {
                self.charge_class_item()?;
                State::Char(
                    Matcher::Class {
                        negated: false,
                        items: vec![ClassItem::Word(true)],
                    },
                    0,
                )
            }
            's' => {
                self.charge_class_item()?;
                State::Char(
                    Matcher::Class {
                        negated: false,
                        items: vec![ClassItem::Space(false)],
                    },
                    0,
                )
            }
            'S' => {
                self.charge_class_item()?;
                State::Char(
                    Matcher::Class {
                        negated: false,
                        items: vec![ClassItem::Space(true)],
                    },
                    0,
                )
            }
            'b' => State::WordBoundary(false, 0),
            'B' => State::WordBoundary(true, 0),
            other => State::Char(Matcher::Exact(self.decode_char_escape(other)?), 0),
        };
        let id = self.push_state(state)?;
        Ok(Frag {
            start: id,
            exits: vec![(id, ExitSlot::Single)],
        })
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
            let Some(c) = self.next() else {
                return Err(self.err("incomplete hex escape in regular expression"));
            };
            let Some(d) = c.to_digit(16) else {
                return Err(self.err("invalid hex escape in regular expression"));
            };
            val = (val << 4) | d;
        }
        char::from_u32(val).ok_or_else(|| self.err("invalid Unicode scalar in regular expression"))
    }

    fn parse_class(&mut self) -> Result<Frag, ScriptError> {
        let negated = if self.peek() == Some('^') {
            self.pos += 1;
            true
        } else {
            false
        };
        let mut items = Vec::new();
        while let Some(ch) = self.next() {
            if ch == ']' {
                let id = self.push_state(State::Char(Matcher::Class { negated, items }, 0))?;
                return Ok(Frag {
                    start: id,
                    exits: vec![(id, ExitSlot::Single)],
                });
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
        let Some(esc) = self.next() else {
            return Err(self.err("trailing `\\` in character class"));
        };
        Ok(match esc {
            'd' => ClassItem::Digit(false),
            'D' => ClassItem::Digit(true),
            'w' => ClassItem::Word(false),
            'W' => ClassItem::Word(true),
            's' => ClassItem::Space(false),
            'S' => ClassItem::Space(true),
            other => ClassItem::Single(self.decode_char_escape(other)?),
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
