//! Marks inside one block of text. Every pass moves forward only, so the time
//! taken grows with the length of the text whatever it contains.
use super::super::Destination;
use gpui::SharedString;
use iris_app::resume::TimeLink;
use std::{collections::HashMap, ops::Range};

const CAPTION: usize = 256;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Mark {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
    /// A time, drawn as a small label.
    pub stamp: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Link {
    pub range: Range<usize>,
    /// As written in the note, which is also what the editor hands over.
    pub target: String,
    pub stamp: bool,
}

/// Text ready to draw.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Rich {
    pub text: SharedString,
    /// Lengths that add up to the whole text.
    pub runs: Vec<(usize, Mark)>,
    /// In order and never overlapping.
    pub links: Vec<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Piece {
    Text(Rich),
    /// `digest` is `None` when the note names no valid one.
    Picture {
        digest: Option<String>,
        caption: SharedString,
    },
}

/// Text with its attached pictures set apart.
pub(super) fn pieces(source: &str) -> Vec<Piece> {
    emit(&emphasize(tokens(source)), true)
}

/// Text alone. An attached picture becomes a link with its caption.
pub(super) fn rich(source: &str) -> Rich {
    match emit(&emphasize(tokens(source)), false).pop() {
        Some(Piece::Text(text)) => text,
        _ => Rich::default(),
    }
}

pub(super) fn plain(source: &str) -> String {
    rich(source).text.replace('\n', " ")
}

/// The words of a line, without its times, points and attached pictures.
pub(super) fn words(source: &str) -> String {
    let rich = rich(source);
    let mut words = String::new();
    let mut from = 0;
    for link in &rich.links {
        if matches!(
            Destination::parse(&link.target),
            Some(Destination::Time(_) | Destination::Point(_) | Destination::Picture(_))
        ) {
            words.push_str(&rich.text[from..link.range.start]);
            from = link.range.end;
        }
    }
    words.push_str(&rich.text[from..]);
    words.trim().replace('\n', " ")
}

/// `12:41` or `1:12:41`.
pub(super) fn clock(position_ms: u64) -> String {
    let seconds = position_ms / 1000;
    let (h, m, s) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Style {
    Bold,
    Italic,
    Strike,
}

/// A run of `*`, `_` or `~~`. `count` is what is left once pairs are matched.
struct Delimiter {
    mark: u8,
    count: usize,
    opens: bool,
    closes: bool,
    on: Vec<Style>,
    off: Vec<Style>,
}

enum Token<'a> {
    Text(&'a str),
    Code(&'a str),
    Delimiter(Delimiter),
    LinkStart(&'a str),
    LinkEnd,
    Stamp(u64, &'a str),
    Image(String, &'a str),
}

/// Finds the next `what`. Asked about ever later places, it reads the text once.
struct Ahead<'a> {
    source: &'a str,
    what: &'static str,
    found: Option<usize>,
}

impl<'a> Ahead<'a> {
    fn new(source: &'a str, what: &'static str) -> Self {
        Self {
            source,
            what,
            found: None,
        }
    }

    /// The end of the text when there is none.
    fn from(&mut self, at: usize) -> usize {
        match self.found {
            Some(found) if found >= at => found,
            _ => {
                let found = self.source[at..]
                    .find(self.what)
                    .map_or(self.source.len(), |i| at + i);
                self.found = Some(found);
                found
            }
        }
    }
}

/// Where each length of backtick run starts.
fn ticks(source: &str) -> HashMap<usize, Vec<usize>> {
    let mut runs: HashMap<usize, Vec<usize>> = HashMap::new();
    let bytes = source.as_bytes();
    let mut at = 0;
    while let Some(start) = source[at..].find('`').map(|i| at + i) {
        let len = bytes[start..].iter().take_while(|b| **b == b'`').count();
        runs.entry(len).or_default().push(start);
        at = start + len;
    }
    runs
}

struct Bracket {
    token: usize,
    start: usize,
    image: bool,
}

fn tokens(source: &str) -> Vec<Token<'_>> {
    let bytes = source.as_bytes();
    let ticks = ticks(source);
    let mut double = Ahead::new(source, "]]");
    let mut paren = Ahead::new(source, ")");
    let mut newline = Ahead::new(source, "\n");
    let mut tokens = Vec::new();
    let mut brackets: Vec<Bracket> = Vec::new();
    // Links do not nest: brackets below this are plain text, unless an image.
    let mut inactive = 0;
    let mut at = 0;
    while at < bytes.len() {
        let next = source[at..]
            .find(['\\', '`', '[', ']', '!', '*', '_', '~'])
            .map_or(source.len(), |i| at + i);
        if next > at {
            tokens.push(Token::Text(&source[at..next]));
            at = next;
            continue;
        }
        let text = |len: usize| Token::Text(&source[at..at + len]);
        match bytes[at] {
            b'\\' => match bytes.get(at + 1) {
                Some(b) if b.is_ascii_punctuation() || *b == b'\n' => {
                    tokens.push(Token::Text(&source[at + 1..at + 2]));
                    at += 2;
                }
                _ => {
                    tokens.push(text(1));
                    at += 1;
                }
            },
            b'`' => {
                let len = bytes[at..].iter().take_while(|b| **b == b'`').count();
                let open = at + len;
                let close = ticks.get(&len).and_then(|starts| {
                    starts
                        .get(starts.partition_point(|start| *start < open))
                        .copied()
                });
                if let Some(close) = close {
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
                    tokens.push(text(len));
                    at = open;
                }
            }
            b'[' => {
                if bytes.get(at + 1) == Some(&b'[') {
                    let end = double.from(at + 2);
                    let name = &source[at + 2..end];
                    if end < source.len()
                        && !name.is_empty()
                        && !name.starts_with('#')
                        && end < newline.from(at)
                    {
                        tokens.push(Token::LinkStart(name));
                        tokens.push(Token::Text(name));
                        tokens.push(Token::LinkEnd);
                        // It cannot sit inside another link.
                        inactive = brackets.len();
                        at = end + 2;
                        continue;
                    }
                }
                brackets.push(Bracket {
                    token: tokens.len(),
                    start: at + 1,
                    image: false,
                });
                tokens.push(text(1));
                at += 1;
            }
            b'!' if bytes.get(at + 1) == Some(&b'[') => {
                brackets.push(Bracket {
                    token: tokens.len(),
                    start: at + 2,
                    image: true,
                });
                tokens.push(text(2));
                at += 2;
            }
            b']' => {
                let live = brackets.len() > inactive;
                let bracket = brackets.pop().filter(|b| live || b.image);
                inactive = inactive.min(brackets.len());
                let target = (bracket.is_some() && bytes.get(at + 1) == Some(&b'('))
                    .then(|| (at + 2, paren.from(at + 2)))
                    .filter(|(_, end)| *end < source.len() && *end < newline.from(at))
                    .map(|(start, end)| (destination(&source[start..end]), end + 1));
                match (bracket, target) {
                    (Some(bracket), Some((target, end))) if !target.is_empty() => {
                        let label = &source[bracket.start..at];
                        if bracket.image {
                            let caption = flatten(&tokens[bracket.token + 1..]);
                            tokens.truncate(bracket.token);
                            tokens.push(Token::Image(caption, target));
                        } else {
                            link(&mut tokens, bracket.token, label, target);
                            inactive = brackets.len();
                        }
                        at = end;
                    }
                    _ => {
                        tokens.push(text(1));
                        at += 1;
                    }
                }
            }
            mark @ (b'*' | b'_' | b'~') => {
                let count = bytes[at..].iter().take_while(|b| **b == mark).count();
                let known = if mark == b'~' { count == 2 } else { count <= 3 };
                if known {
                    let before = source[..at].chars().next_back();
                    let after = source[at + count..].chars().next();
                    let inside = |c: Option<char>| c.is_some_and(|c| !c.is_whitespace());
                    // snake_case stays as it is.
                    let word =
                        |c: Option<char>| mark == b'_' && c.is_some_and(char::is_alphanumeric);
                    tokens.push(Token::Delimiter(Delimiter {
                        mark,
                        count,
                        opens: inside(after) && !word(before),
                        closes: inside(before) && !word(after),
                        on: Vec::new(),
                        off: Vec::new(),
                    }));
                } else {
                    tokens.push(text(count));
                }
                at += count;
            }
            _ => {
                tokens.push(text(1));
                at += 1;
            }
        }
    }
    tokens
}

/// Without the title: `x "50 center"`.
fn destination(raw: &str) -> &str {
    let raw = raw.trim();
    match raw.strip_suffix('"').and_then(|r| r.rfind(" \"")) {
        Some(end) => raw[..end].trim_end(),
        None => raw,
    }
}

fn link<'a>(tokens: &mut Vec<Token<'a>>, start: usize, label: &str, target: &'a str) {
    match Destination::parse(target) {
        Some(Destination::Time(TimeLink { position_ms, .. }))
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
        // Nowhere to go, so it does not look like a link.
        None => tokens[start] = Token::Text(""),
    }
}

/// A caption. Pictures nested in captions would copy it again and again, so
/// it stops growing after a while.
fn flatten(tokens: &[Token<'_>]) -> String {
    let mut text = String::new();
    for token in tokens {
        if text.len() > CAPTION {
            break;
        }
        match token {
            Token::Text(part) | Token::Code(part) => text.push_str(part),
            Token::Delimiter(d) => text.extend(std::iter::repeat_n(char::from(d.mark), d.count)),
            Token::Stamp(at, _) => text.push_str(&clock(*at)),
            Token::Image(caption, _) => {
                text.extend(caption.chars().take(CAPTION));
            }
            Token::LinkStart(_) | Token::LinkEnd => {}
        }
    }
    text
}

fn pairs(open: usize, close: usize) -> bool {
    open == close || open == 3 || close == 3
}

/// Openers waiting for their end, and how many there are of each kind.
#[derive(Default)]
struct Openers {
    stack: Vec<usize>,
    waiting: HashMap<(u8, usize), usize>,
}

impl Openers {
    fn push(&mut self, at: usize, mark: u8, count: usize) {
        self.stack.push(at);
        *self.waiting.entry((mark, count)).or_default() += 1;
    }

    fn pop(&mut self, tokens: &[Token<'_>]) -> Option<usize> {
        let at = self.stack.pop()?;
        if let Token::Delimiter(d) = &tokens[at]
            && let Some(waiting) = self.waiting.get_mut(&(d.mark, d.count))
        {
            *waiting -= 1;
        }
        Some(at)
    }

    /// Drops openers above the match. Knowing that there is one first keeps
    /// the whole pass linear.
    fn matching(&mut self, tokens: &[Token<'_>], mark: u8, count: usize) -> Option<usize> {
        if !(1..=3).any(|n| {
            pairs(n, count) && self.waiting.get(&(mark, n)).is_some_and(|found| *found > 0)
        }) {
            return None;
        }
        while let Some(at) = self.pop(tokens) {
            if let Token::Delimiter(d) = &tokens[at]
                && d.mark == mark
                && pairs(d.count, count)
            {
                return Some(at);
            }
        }
        None
    }
}

fn emphasize(mut tokens: Vec<Token<'_>>) -> Vec<Token<'_>> {
    let mut openers = Openers::default();
    // Marks inside a link pair up among themselves.
    let mut outside = None;
    for at in 0..tokens.len() {
        let (mark, mut left, opens, closes) = match &tokens[at] {
            Token::Delimiter(d) => (d.mark, d.count, d.opens, d.closes),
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
            && let Some(opener) = openers.matching(&tokens, mark, left)
        {
            let Token::Delimiter(open) = &mut tokens[opener] else {
                break;
            };
            let used = open.count.min(left).min(2);
            let style = match (mark, used) {
                (b'~', _) => Style::Strike,
                (_, 2) => Style::Bold,
                _ => Style::Italic,
            };
            open.count -= used;
            open.on.push(style);
            let rest = open.count;
            left -= used;
            if rest > 0 {
                openers.push(opener, mark, rest);
            }
            if let Token::Delimiter(close) = &mut tokens[at] {
                close.count = left;
                close.off.push(style);
            }
        }
        if opens && left > 0 {
            openers.push(at, mark, left);
        }
    }
    tokens
}

#[derive(Default)]
struct Writer {
    text: String,
    runs: Vec<(usize, Mark)>,
    links: Vec<Link>,
}

impl Writer {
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

    fn finish(self) -> Option<Rich> {
        let Self {
            mut text,
            mut runs,
            mut links,
        } = self;
        let len = text.trim_end().len();
        let mut extra = text.len() - len;
        text.truncate(len);
        while extra > 0
            && let Some((run, _)) = runs.last_mut()
        {
            let cut = extra.min(*run);
            *run -= cut;
            extra -= cut;
            if *run == 0 {
                runs.pop();
            }
        }
        for link in &mut links {
            link.range.end = link.range.end.min(len);
        }
        links.retain(|link| !link.range.is_empty());
        (!text.is_empty()).then(|| Rich {
            text: text.into(),
            runs,
            links,
        })
    }
}

fn emit(tokens: &[Token<'_>], apart: bool) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let mut writer = Writer::default();
    let mut depth = [0usize; 3];
    let mut open: Option<(usize, &str)> = None;
    for token in tokens {
        let mark = Mark {
            bold: depth[Style::Bold as usize] > 0,
            italic: depth[Style::Italic as usize] > 0,
            strike: depth[Style::Strike as usize] > 0,
            link: open.is_some(),
            ..Mark::default()
        };
        match token {
            Token::Text(text) => writer.push(text, mark),
            Token::Code(text) => {
                writer.push(&text.replace('\n', " "), Mark { code: true, ..mark });
            }
            Token::Delimiter(d) => {
                for style in &d.off {
                    depth[*style as usize] -= 1;
                }
                if d.count > 0 {
                    let left = String::from(char::from(d.mark)).repeat(d.count);
                    writer.push(&left, mark);
                }
                for style in &d.on {
                    depth[*style as usize] += 1;
                }
            }
            Token::LinkStart(target) => open = Some((writer.text.len(), target)),
            Token::LinkEnd => {
                if let Some((start, target)) = open.take() {
                    writer.link(start, target, false);
                }
            }
            Token::Stamp(position, target) => {
                let start = writer.text.len();
                let mark = Mark {
                    link: true,
                    stamp: true,
                    ..mark
                };
                writer.push(&clock(*position), mark);
                writer.link(start, target, true);
            }
            Token::Image(caption, target) => {
                let attached = target.strip_prefix("attachment:");
                if apart && let Some(digest) = attached {
                    if let Some((start, target)) = open {
                        writer.link(start, target, false);
                    }
                    pieces.extend(std::mem::take(&mut writer).finish().map(Piece::Text));
                    open = open.map(|(_, target)| (0, target));
                    pieces.push(Piece::Picture {
                        digest: valid(digest).then(|| digest.to_owned()),
                        caption: caption.trim().replace('\n', " ").into(),
                    });
                } else {
                    let known = open.is_some() || Destination::parse(target).is_some();
                    let start = writer.text.len();
                    writer.push(
                        caption,
                        Mark {
                            link: known,
                            ..mark
                        },
                    );
                    if open.is_none() && known {
                        writer.link(start, target, false);
                    }
                }
            }
        }
    }
    pieces.extend(writer.finish().map(Piece::Text));
    pieces
}

/// SHA-256 as the store writes it.
fn valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
