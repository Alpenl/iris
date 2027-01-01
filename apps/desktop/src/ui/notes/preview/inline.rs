//! Marks inside one block of text. Strictly linear in input length.
use super::super::{Destination, is_own, valid_digest};
use gpui::SharedString;
use iris_app::resume::clock;
use std::{borrow::Cow, ops::Range, sync::Arc, time::Duration};

const CAPTION: usize = 256;
const MAX_LINK_DEST: usize = 2048;
const SPECIAL: [bool; 256] = {
    let (mut t, b, mut i) = ([false; 256], b"\\`[]!*_~", 0);
    while i < b.len() {
        t[b[i] as usize] = true;
        i += 1;
    }
    t
};

#[inline]
fn find_special(bytes: &[u8], i: usize) -> usize {
    bytes[i..]
        .iter()
        .position(|&b| SPECIAL[b as usize])
        .map_or(bytes.len(), |rel| i + rel)
}

#[inline]
fn run_len(bytes: &[u8], at: usize, mark: u8) -> usize {
    let mut i = at;
    while i < bytes.len() && bytes[i] == mark {
        i += 1;
    }
    i - at
}

#[inline]
fn is_plain(s: &str) -> bool {
    find_special(s.as_bytes(), 0) == s.len()
}

#[inline]
fn neighbor_char(s: &str, at: usize, back: bool) -> Option<char> {
    let &b = s
        .as_bytes()
        .get(if back { at.checked_sub(1)? } else { at })?;
    if b < 0x80 {
        Some(char::from(b))
    } else if back {
        s[..at].chars().next_back()
    } else {
        s[at..].chars().next()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Mark(pub u8);

impl Mark {
    pub const BOLD: u8 = 1 << 0;
    pub const ITALIC: u8 = 1 << 1;
    pub const STRIKE: u8 = 1 << 2;
    pub const CODE: u8 = 1 << 3;
    pub const LINK: u8 = 1 << 4;
    pub const STAMP: u8 = 1 << 5;

    #[inline]
    pub const fn has(self, bit: u8) -> bool {
        self.0 & bit != 0
    }

    #[inline]
    pub const fn with(self, bit: u8) -> Self {
        Self(self.0 | bit)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Link {
    pub range: Range<usize>,
    pub target: String,
    pub stamp: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Rich {
    pub text: SharedString,
    pub runs: Vec<(usize, Mark)>,
    pub links: Option<Arc<[Link]>>,
}

impl Rich {
    #[inline]
    pub fn links(&self) -> &[Link] {
        self.links.as_deref().unwrap_or(&[])
    }

    #[inline]
    pub fn is_plain(&self) -> bool {
        self.runs.len() <= 1 && self.runs.first().is_none_or(|r| r.1.0 == 0)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Piece {
    Text(Rich),
    Picture(Option<String>, SharedString),
}

fn plain_rich(source: &str) -> Option<Rich> {
    let t = source.trim();
    (!t.is_empty()).then(|| Rich {
        text: Arc::<str>::from(t).into(),
        runs: vec![(t.len(), Mark::default())],
        links: None,
    })
}

fn parse_pieces(source: &str, apart: bool) -> Vec<Piece> {
    if is_plain(source) {
        return plain_rich(source).map(Piece::Text).into_iter().collect();
    }
    let (mut toks, captions, emph) = tokens(source);
    if emph {
        emphasize(&mut toks);
    }
    emit(&toks, &captions, source.len(), apart)
}

pub(super) fn pieces(source: &str) -> Vec<Piece> {
    parse_pieces(source, true)
}

pub(super) fn rich(source: &str) -> Rich {
    if is_plain(source) {
        return plain_rich(source).unwrap_or_default();
    }
    match parse_pieces(source, false).pop() {
        Some(Piece::Text(text)) => text,
        _ => Rich::default(),
    }
}

pub(super) fn plain_cow(source: &str) -> Cow<'_, str> {
    if is_plain(source) {
        return one_line_cow(source.trim());
    }
    Cow::Owned(one_line(&rich(source).text))
}

pub(super) fn plain(source: &str) -> String {
    plain_cow(source).into_owned()
}

pub(super) fn words_and_plain(source: &str) -> (String, String) {
    if is_plain(source) {
        let s = one_line(source.trim());
        return (s.clone(), s);
    }
    let r = rich(source);
    let plain = one_line(&r.text);
    if r.links().is_empty() {
        return (plain.clone(), plain);
    }
    let (mut words, mut from) = (String::with_capacity(r.text.len()), 0);
    for link in r.links() {
        if is_own(&link.target) {
            words.push_str(&r.text[from..link.range.start]);
            from = link.range.end;
        }
    }
    words.push_str(&r.text[from..]);
    (one_line(words.trim()), plain)
}

fn one_line_cow(text: &str) -> Cow<'_, str> {
    if text.as_bytes().contains(&b'\n') {
        Cow::Owned(text.replace('\n', " "))
    } else {
        Cow::Borrowed(text)
    }
}

fn one_line(text: &str) -> String {
    one_line_cow(text).into_owned()
}

// Each `Delimiter` starts with `count <= 3`, and `count == 2` only pairs with
// `>= 2`, so each `ON_*`/`OFF_*` bit fires at most once per delimiter.
const OPENS: u8 = 1 << 0;
const CLOSES: u8 = 1 << 1;
const ON_BOLD: u8 = 1 << 2;
const ON_ITALIC: u8 = 1 << 3;
const ON_STRIKE: u8 = 1 << 4;
const OFF_BOLD: u8 = 1 << 5;
const OFF_ITALIC: u8 = 1 << 6;
const OFF_STRIKE: u8 = 1 << 7;

#[derive(Clone, Copy)]
struct Delimiter {
    mark: u8,
    count: u8,
    flags: u8,
}

#[derive(Clone, Copy)]
enum Token<'a> {
    Text(&'a str),
    Code(&'a str),
    Delimiter(Delimiter),
    LinkStart(&'a str),
    LinkEnd,
    Stamp(u64, &'a str),
    Image(usize, &'a str),
}

pub(super) struct Ahead<'a> {
    source: &'a str,
    what: &'static str,
    found: Option<usize>,
}

impl<'a> Ahead<'a> {
    pub(super) fn new(source: &'a str, what: &'static str) -> Self {
        Self {
            source,
            what,
            found: None,
        }
    }

    #[inline]
    pub(super) fn from(&mut self, at: usize) -> usize {
        if let Some(f) = self.found.filter(|&f| f >= at) {
            return f;
        }
        let f = self.source[at..]
            .find(self.what)
            .map_or(self.source.len(), |i| at + i);
        *self.found.insert(f)
    }
}

#[derive(Default)]
struct Ticks {
    built: bool,
    small: [Vec<usize>; 4],
    other: Vec<(usize, Vec<usize>)>,
}

impl Ticks {
    fn next_after(&mut self, source: &str, len: usize, open: usize) -> Option<usize> {
        if !self.built {
            self.built = true;
            let (bytes, mut at) = (source.as_bytes(), open);
            while let Some(rel) = source[at..].find('`') {
                let start = at + rel;
                let run = run_len(bytes, start, b'`');
                if run < 4 {
                    self.small[run].push(start);
                } else if let Some((_, list)) = self.other.iter_mut().find(|(k, _)| *k == run) {
                    list.push(start);
                } else {
                    self.other.push((run, vec![start]));
                }
                at = start + run;
            }
        }
        let s = if len < 4 {
            &self.small[len]
        } else {
            &self.other.iter().find(|(k, _)| *k == len)?.1
        };
        s.get(s.partition_point(|x| *x < open)).copied()
    }
}

fn tokens(source: &str) -> (Vec<Token<'_>>, Vec<String>, bool) {
    let (bytes, mut ticks) = (source.as_bytes(), Ticks::default());
    let (mut double, mut link_mid, mut paren, mut newline) = (
        Ahead::new(source, "]]"),
        Ahead::new(source, "]("),
        Ahead::new(source, ")"),
        Ahead::new(source, "\n"),
    );
    let (mut tokens, mut captions, mut brackets) =
        (Vec::new(), Vec::new(), Vec::<(usize, usize, bool)>::new());
    let (mut has_open, mut has_close, mut inactive, mut at) = (false, false, 0, 0);
    while at < bytes.len() {
        let next = find_special(bytes, at);
        if next > at {
            tokens.push(Token::Text(&source[at..next]));
            at = next;
            continue;
        }
        match bytes[at] {
            b'\\'
                if bytes
                    .get(at + 1)
                    .is_some_and(|b| b.is_ascii_punctuation() || *b == b'\n') =>
            {
                tokens.push(Token::Text(&source[at + 1..at + 2]));
                at += 2;
                continue;
            }
            b'`' => {
                let len = run_len(bytes, at, b'`');
                let open = at + len;
                if let Some(close) = ticks.next_after(source, len, open) {
                    let mut code = &source[open..close];
                    if !code.trim().is_empty()
                        && let Some(inner) =
                            code.strip_prefix(' ').and_then(|c| c.strip_suffix(' '))
                    {
                        code = inner;
                    }
                    tokens.push(Token::Code(code));
                    at = close + len;
                } else {
                    tokens.push(Token::Text(&source[at..open]));
                    at = open;
                }
                continue;
            }
            b'[' | b'!' if bytes[at] == b'[' || bytes.get(at + 1) == Some(&b'[') => {
                let image = bytes[at] == b'!';
                if !image && bytes.get(at + 1) == Some(&b'[') {
                    let end = double.from(at + 2);
                    if end < source.len() && end < newline.from(at) {
                        let name = &source[at + 2..end];
                        if !name.is_empty() && !name.starts_with('#') {
                            tokens.extend([
                                Token::LinkStart(name),
                                Token::Text(name),
                                Token::LinkEnd,
                            ]);
                            (inactive, at) = (brackets.len(), end + 2);
                            continue;
                        }
                    }
                }
                let start = at + 1 + usize::from(image);
                let mid = link_mid.from(start);
                if mid < source.len() && paren.from(mid + 2) < source.len() {
                    brackets.push((tokens.len(), start, image));
                } else if !image && double.from(start) == source.len() {
                    let run = run_len(bytes, at, b'[');
                    tokens.push(Token::Text(&source[at..at + run]));
                    at += run;
                    continue;
                }
                tokens.push(Token::Text(&source[at..start]));
                at = start;
                continue;
            }
            b']' => {
                let live = brackets.len() > inactive;
                let bracket = brackets.pop().filter(|b| live || b.2);
                inactive = inactive.min(brackets.len());
                let target = (bracket.is_some() && bytes.get(at + 1) == Some(&b'('))
                    .then(|| (at + 2, newline.from(at)))
                    .filter(|&(s, line_end)| paren.from(s) < line_end)
                    .and_then(|(s, line_end)| scan_destination(source, s, line_end));
                if let (Some((tok, start, image)), Some((target, end))) = (bracket, target)
                    && !target.is_empty()
                {
                    if image {
                        let cap = flatten(&tokens[tok + 1..], &captions);
                        if let Some(Token::Image(base, _)) = tokens[tok + 1..]
                            .iter()
                            .find(|t| matches!(t, Token::Image(..)))
                        {
                            captions.truncate(*base);
                        }
                        let idx = captions.len();
                        captions.push(cap);
                        tokens.truncate(tok);
                        tokens.push(Token::Image(idx, target));
                    } else {
                        link(&mut tokens, tok, &source[start..at], target);
                        inactive = brackets.len();
                    }
                    at = end;
                    continue;
                }
            }
            mark @ (b'*' | b'_' | b'~') => {
                let count = run_len(bytes, at, mark);
                if if mark == b'~' { count == 2 } else { count <= 3 } {
                    let (before, after) = (
                        neighbor_char(source, at, true),
                        neighbor_char(source, at + count, false),
                    );
                    let inside = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace());
                    let word =
                        |c: Option<char>| mark == b'_' && c.is_some_and(char::is_alphanumeric);
                    let (opens, closes) = (
                        inside(after) && !word(before),
                        inside(before) && !word(after),
                    );
                    (has_open, has_close) = (has_open | opens, has_close | closes);
                    tokens.push(Token::Delimiter(Delimiter {
                        mark,
                        count: count as u8,
                        flags: (u8::from(opens) * OPENS) | (u8::from(closes) * CLOSES),
                    }));
                } else {
                    tokens.push(Token::Text(&source[at..at + count]));
                }
                at += count;
                continue;
            }
            _ => {}
        }
        tokens.push(Token::Text(&source[at..at + 1]));
        at += 1;
    }
    (tokens, captions, has_open && has_close)
}

fn scan_destination(source: &str, start: usize, line_end: usize) -> Option<(&str, usize)> {
    let slice = &source[start..line_end.min(start + MAX_LINK_DEST)];
    let bytes = slice.as_bytes();
    let skip_ws = |mut i: usize| {
        while matches!(bytes.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        i
    };
    let url_start = skip_ws(0);
    let (mut i, mut depth) = (url_start, 0u8);
    while i < bytes.len() {
        match bytes[i] {
            b')' if depth == 0 => return Some((&slice[url_start..i], start + i + 1)),
            b')' => depth -= 1,
            b'(' if depth < 4 => depth += 1,
            b'(' | b'[' | b'\r' | b'\n' => return None,
            b' ' | b'\t' if depth == 0 => break,
            b' ' | b'\t' => return None,
            _ => {}
        }
        i += 1;
    }
    let url = &slice[url_start..i];
    i = skip_ws(i);
    if bytes.get(i) == Some(&b'"') {
        let close = slice.get(i + 1..)?.find('"')?;
        if slice[i + 1..i + 1 + close].contains(['\r', '\n']) {
            return None;
        }
        i = skip_ws(i + 1 + close + 1);
    }
    (depth == 0 && bytes.get(i) == Some(&b')')).then_some((url, start + i + 1))
}

fn link<'a>(tokens: &mut Vec<Token<'a>>, start: usize, label: &str, target: &'a str) {
    match Destination::parse(target) {
        Some(Destination::Time { position_ms, .. })
            if label.bytes().any(|b| b.is_ascii_digit())
                && label
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.')) =>
        {
            tokens.truncate(start);
            tokens.push(Token::Stamp(position_ms, target));
        }
        Some(_) => {
            tokens[start] = Token::LinkStart(target);
            tokens.push(Token::LinkEnd);
        }
        None => tokens[start] = Token::Text(""),
    }
}

fn flatten(tokens: &[Token<'_>], captions: &[String]) -> String {
    let mut text = String::new();
    for &token in tokens {
        if text.len() > CAPTION {
            break;
        }
        match token {
            Token::Text(p) | Token::Code(p) => {
                let rem = (CAPTION + 1).saturating_sub(text.len());
                let end = if p.len() <= rem {
                    p.len()
                } else {
                    p.floor_char_boundary(rem)
                };
                text.push_str(&p[..end]);
            }
            Token::Delimiter(d) => text.push_str(leftover(d.mark, d.count)),
            Token::Stamp(at, _) => text.push_str(&clock(Duration::from_millis(at))),
            Token::Image(idx, _) => {
                let c = &captions[idx];
                let end = if c.is_ascii() {
                    c.len().min(CAPTION)
                } else {
                    c.char_indices().nth(CAPTION).map_or(c.len(), |(i, _)| i)
                };
                text.push_str(&c[..end]);
            }
            Token::LinkStart(_) | Token::LinkEnd => {}
        }
    }
    text
}

#[inline]
fn leftover(mark: u8, count: u8) -> &'static str {
    &(match mark {
        b'*' => "***",
        b'_' => "___",
        _ => "~~",
    })[..count as usize]
}

#[derive(Default)]
struct Openers {
    stack: Vec<usize>,
    waiting: [[usize; 3]; 3],
}

impl Openers {
    #[inline]
    fn slot(mark: u8) -> usize {
        usize::from(mark != b'*') + usize::from(mark == b'~')
    }

    #[inline]
    fn push(&mut self, at: usize, mark: u8, count: u8) {
        self.stack.push(at);
        self.waiting[Self::slot(mark)][count as usize - 1] += 1;
    }

    #[inline]
    fn matching(&mut self, tokens: &[Token<'_>], mark: u8, count: u8) -> Option<usize> {
        let row = &self.waiting[Self::slot(mark)];
        if !(row[2] > 0 || (count != 2 && row[0] > 0) || (count != 1 && row[1] > 0)) {
            return None;
        }
        while let Some(at) = self.stack.pop() {
            if let Token::Delimiter(d) = tokens[at] {
                self.waiting[Self::slot(d.mark)][d.count as usize - 1] -= 1;
                if d.mark == mark && (d.count == count || d.count == 3 || count == 3) {
                    return Some(at);
                }
            }
        }
        None
    }
}

fn emphasize(tokens: &mut [Token<'_>]) {
    let (mut openers, mut outside) = (Openers::default(), None);
    for at in 0..tokens.len() {
        let (mark, mut left, opens, closes) = match tokens[at] {
            Token::Delimiter(d) => (d.mark, d.count, d.flags & OPENS != 0, d.flags & CLOSES != 0),
            Token::LinkStart(_) => {
                outside = Some(std::mem::take(&mut openers));
                continue;
            }
            Token::LinkEnd => {
                openers = outside.take().unwrap_or_default();
                continue;
            }
            _ => continue,
        };
        while closes
            && left > 0
            && let Some(opener) = openers.matching(tokens, mark, left)
        {
            let Token::Delimiter(open) = &mut tokens[opener] else {
                break;
            };
            let used = open.count.min(left).min(2);
            let (on_bit, off_bit) = match (mark, used) {
                (b'~', _) => (ON_STRIKE, OFF_STRIKE),
                (_, 2) => (ON_BOLD, OFF_BOLD),
                _ => (ON_ITALIC, OFF_ITALIC),
            };
            open.count -= used;
            open.flags |= on_bit;
            left -= used;
            if open.count > 0 {
                openers.push(opener, mark, open.count);
            }
            if let Token::Delimiter(close) = &mut tokens[at] {
                close.count = left;
                close.flags |= off_bit;
            }
        }
        if opens && left > 0 {
            openers.push(at, mark, left);
        }
    }
}

#[derive(Default)]
struct Writer {
    text: String,
    runs: Vec<(usize, Mark)>,
    links: Vec<Link>,
}

impl Writer {
    #[inline]
    fn push(&mut self, text: &str, mark: Mark) {
        let text = if self.text.is_empty() {
            text.trim_start()
        } else {
            text
        };
        if text.is_empty() {
            return;
        }
        self.text.push_str(text);
        match self.runs.last_mut() {
            Some((len, last)) if *last == mark => *len += text.len(),
            _ => self.runs.push((text.len(), mark)),
        }
    }

    fn link(&mut self, start: usize, target: &str, stamp: bool) {
        if self.text.len() > start {
            self.links.push(Link {
                range: start..self.text.len(),
                target: target.to_owned(),
                stamp,
            });
        }
    }

    fn finish(mut self) -> Option<Rich> {
        let len = self.text.trim_end().len();
        let mut extra = self.text.len() - len;
        self.text.truncate(len);
        while extra > 0
            && let Some((run, _)) = self.runs.last_mut()
        {
            let cut = extra.min(*run);
            (*run, extra) = (*run - cut, extra - cut);
            if *run == 0 {
                self.runs.pop();
            }
        }
        self.links
            .iter_mut()
            .for_each(|l| l.range.end = l.range.end.min(len));
        self.links.retain(|l| !l.range.is_empty());
        (!self.text.is_empty()).then(|| Rich {
            text: self.text.into(),
            runs: self.runs,
            links: (!self.links.is_empty()).then(|| self.links.into()),
        })
    }
}

fn emit(tokens: &[Token<'_>], captions: &[String], hint: usize, apart: bool) -> Vec<Piece> {
    let (mut pieces, mut w) = (Vec::new(), Writer::default());
    if !apart || captions.is_empty() {
        w.text.reserve(hint);
    }
    let (mut depth, mut open) = ([0usize; 3], None::<(usize, &str)>);
    for &token in tokens {
        let mark = Mark(
            (u8::from(depth[0] > 0) * Mark::BOLD)
                | (u8::from(depth[1] > 0) * Mark::ITALIC)
                | (u8::from(depth[2] > 0) * Mark::STRIKE)
                | (u8::from(open.is_some()) * Mark::LINK),
        );
        match token {
            Token::Text(t) => w.push(t, mark),
            Token::Code(t) => w.push(&one_line_cow(t), mark.with(Mark::CODE)),
            Token::Delimiter(d) => {
                if d.flags >= ON_BOLD {
                    for (i, bit) in [OFF_BOLD, OFF_ITALIC, OFF_STRIKE].into_iter().enumerate() {
                        depth[i] -= usize::from(d.flags & bit != 0);
                    }
                }
                if d.count > 0 {
                    w.push(leftover(d.mark, d.count), mark);
                }
                if d.flags >= ON_BOLD {
                    for (i, bit) in [ON_BOLD, ON_ITALIC, ON_STRIKE].into_iter().enumerate() {
                        depth[i] += usize::from(d.flags & bit != 0);
                    }
                }
            }
            Token::LinkStart(target) => open = Some((w.text.len(), target)),
            Token::LinkEnd => {
                if let Some((start, target)) = open.take() {
                    w.link(start, target, false);
                }
            }
            Token::Stamp(pos, target) => {
                let start = w.text.len();
                w.push(
                    &clock(Duration::from_millis(pos)),
                    mark.with(Mark::LINK | Mark::STAMP),
                );
                w.link(start, target, true);
            }
            Token::Image(idx, target) => {
                let cap = &captions[idx];
                if apart && let Some(digest) = target.strip_prefix("attachment:") {
                    if let Some((s, t)) = open {
                        w.link(s, t, false);
                    }
                    pieces.extend(std::mem::take(&mut w).finish().map(Piece::Text));
                    open = open.map(|(_, t)| (0, t));
                    pieces.push(Piece::Picture(
                        valid_digest(digest).then(|| digest.to_owned()),
                        one_line(cap.trim()).into(),
                    ));
                } else {
                    let known = open.is_some() || Destination::parse(target).is_some();
                    let start = w.text.len();
                    w.push(cap, if known { mark.with(Mark::LINK) } else { mark });
                    if open.is_none() && known {
                        w.link(start, target, false);
                    }
                }
            }
        }
    }
    pieces.extend(w.finish().map(Piece::Text));
    pieces
}
