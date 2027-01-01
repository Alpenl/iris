//! Splits a note into blocks. Inline marks are left to `inline`.
use std::borrow::Cow;

const COLUMNS: usize = 32;
pub(super) const DEPTH: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(super) struct Line<'a> {
    pub text: &'a str,
    pub offset: usize,
}

#[derive(Debug)]
pub(super) enum Block<'a> {
    Heading(u8, Cow<'a, str>, usize),
    Text(Cow<'a, str>),
    Code(String),
    Quote(Vec<Line<'a>>),
    List(Option<u32>, Vec<(Option<bool>, Vec<Line<'a>>)>),
    Table(usize, Vec<&'a str>),
    Rule,
}

pub(super) struct LineIter<'a> {
    source: &'a str,
    offset: usize,
    done: bool,
}

impl<'a> Iterator for LineIter<'a> {
    type Item = Line<'a>;

    #[inline]
    fn next(&mut self) -> Option<Line<'a>> {
        if self.done {
            return None;
        }
        let start = self.offset;
        let rest = &self.source[start..];
        let nl = rest.find('\n');
        let window = nl.map_or(rest, |n| &rest[..n]);
        if let Some(cr) = window.as_bytes().iter().position(|&b| b == b'\r') {
            self.offset = start + cr + 1 + usize::from(nl == Some(cr + 1));
            return Some(Line {
                text: &rest[..cr],
                offset: start,
            });
        }
        let Some(n) = nl else {
            (self.done, self.offset) = (true, self.source.len());
            return Some(Line {
                text: rest,
                offset: start,
            });
        };
        self.offset = start + n + 1;
        Some(Line {
            text: window,
            offset: start,
        })
    }
}

pub(super) fn iter_lines(source: &str) -> LineIter<'_> {
    LineIter {
        source,
        offset: 0,
        done: false,
    }
}

#[inline]
pub(super) fn may_have_heading(source: &str) -> bool {
    let b = source.as_bytes();
    b.contains(&b'#') || b.contains(&b'=') || b.contains(&b'-')
}

/// Streaming 2-line lookahead block parser.
pub(super) struct Blocks<'a, I> {
    source: I,
    raw: Option<&'a str>,
    look: [Option<Line<'a>>; 2],
    headings_only: bool,
}

impl<'a, I: Iterator<Item = Line<'a>>> Blocks<'a, I> {
    pub fn of(mut source: I, raw: Option<&'a str>, headings_only: bool) -> Self {
        let look = [source.next(), source.next()];
        Self {
            source,
            raw,
            look,
            headings_only,
        }
    }
    #[inline]
    fn peek(&self) -> Option<Line<'a>> {
        self.look[0]
    }
    #[inline]
    fn bump(&mut self) -> Option<Line<'a>> {
        let cur = self.look[0];
        self.look = [self.look[1], self.source.next()];
        cur
    }
    #[inline]
    fn skip_while(&mut self, mut keep: impl FnMut(&'a str) -> bool) {
        while self.peek().is_some_and(|l| keep(l.text)) {
            self.bump();
        }
    }

    fn take_block(
        &mut self,
        mut keep: impl FnMut(&'a str) -> Option<&'a str>,
    ) -> Option<Vec<Line<'a>>> {
        if self.headings_only {
            self.skip_while(|l| keep(l).is_some());
            return None;
        }
        let mut taken = Vec::new();
        while let Some(line) = self.peek()
            && let Some(text) = keep(line.text)
        {
            taken.push(Line {
                text,
                offset: line.offset + (line.text.len() - text.len()),
            });
            self.bump();
        }
        Some(taken)
    }

    fn list(&mut self, first: Marker) -> Option<Block<'a>> {
        let (base, mut items) = (indent(self.peek()?.text), Vec::new());
        while let Some(line) = self.peek() {
            let body = line.text.trim_start();
            let Some(m) = Marker::of(body)
                .filter(|m| m.kind == first.kind && indent(line.text) < base + 2 && !is_rule(body))
            else {
                break;
            };
            self.bump();
            if self.headings_only {
                self.skip_while(|l| is_blank(l) || indent(l) >= base + 2);
                continue;
            }
            let rest = &body[m.len..];
            let gap = rest.len() - rest.trim_start().len();
            let content = indent(line.text) + m.len + if gap > 4 { 1 } else { gap.max(1) };
            let (task, text) = strip_task(rest.trim_start());
            let mut lines = vec![Line {
                text,
                offset: line.offset + (line.text.len() - text.len()),
            }];
            lines.extend(
                self.take_block(|l| {
                    (is_blank(l) || indent(l) >= base + 2).then(|| outdent(l, content))
                })
                .into_iter()
                .flatten(),
            );
            pop_blank_tail(&mut lines, 1);
            items.push((task, lines));
        }
        (!self.headings_only).then_some(Block::List(first.number, items))
    }

    fn paragraph(&mut self) -> Option<Block<'a>> {
        let first = self.bump()?;
        let (first_trimmed, first_end) = (trim_fast(first.text), first.offset + first.text.len());
        let (mut end, mut owned) = (first_end, None::<String>);
        while let Some(line) = self.peek() {
            let body = trim_fast(line.text);
            if body.is_empty() {
                break;
            }
            if indent(line.text) < 4 {
                if let Some(level) = underline(body) {
                    self.bump();
                    let text = match owned {
                        Some(s) => Cow::Owned(s.replace('\n', " ")),
                        None if self.headings_only && end > first_end => Cow::Owned(
                            iter_lines(&self.raw.unwrap_or_default()[first.offset..end])
                                .map(|l| trim_fast(l.text))
                                .collect::<Vec<_>>()
                                .join(" "),
                        ),
                        None => Cow::Borrowed(first_trimmed),
                    };
                    return Some(Block::Heading(level, text, first.offset));
                }
                if self.interrupts(body) {
                    break;
                }
            }
            if self.headings_only {
                end = line.offset + line.text.len();
            } else {
                let s = owned.get_or_insert_with(|| {
                    let mut s = String::with_capacity(first_trimmed.len() + 1 + body.len());
                    s.push_str(first_trimmed);
                    s
                });
                s.push('\n');
                s.push_str(body);
            }
            self.bump();
        }
        (!self.headings_only)
            .then(|| Block::Text(owned.map_or(Cow::Borrowed(first_trimmed), Cow::Owned)))
    }

    #[inline]
    fn table_here(&self) -> Option<usize> {
        self.look[0]
            .zip(self.look[1])
            .and_then(|(a, b)| table_columns(a.text, b.text))
    }

    #[inline]
    fn interrupts(&self, body: &str) -> bool {
        let f = body.as_bytes()[0];
        let special = matches!(
            f,
            b'-' | b'*' | b'+' | b'_' | b'>' | b'#' | b'`' | b'~' | b'0'..=b'9'
        ) && (f == b'>'
            || is_rule(body)
            || heading(body).is_some()
            || fence(body).is_some()
            || Marker::of(body)
                .is_some_and(|m| body.len() > m.len && m.number.is_none_or(|n| n == 1)));
        special || (body.as_bytes().contains(&b'|') && self.table_here().is_some())
    }
}

impl<'a, I: Iterator<Item = Line<'a>>> Iterator for Blocks<'a, I> {
    type Item = Block<'a>;

    fn next(&mut self) -> Option<Block<'a>> {
        loop {
            self.skip_while(is_blank);
            let line = self.peek()?;
            let ind = indent(line.text);
            let block = if ind >= 4 {
                self.take_block(|l| (is_blank(l) || indent(l) >= 4).then(|| outdent(l, 4)))
                    .map(|mut body| {
                        pop_blank_tail(&mut body, 0);
                        Block::Code(join(&body))
                    })
            } else {
                let body = trim_fast(line.text);
                if let Some((mark, width)) = fence(body) {
                    self.bump();
                    let code = self.take_block(|l| {
                        let t = trim_fast(l);
                        (!(t.len() >= width && t.bytes().all(|b| b == mark)))
                            .then(|| outdent(l, ind))
                    });
                    self.bump();
                    code.map(|lines| Block::Code(join(&lines)))
                } else if let Some((level, text)) = heading(body) {
                    self.bump();
                    Some(Block::Heading(level, Cow::Borrowed(text), line.offset))
                } else if is_rule(body) {
                    self.bump();
                    (!self.headings_only).then_some(Block::Rule)
                } else if body.starts_with('>') {
                    self.take_block(|l| {
                        l.trim_start()
                            .strip_prefix('>')
                            .map(|r| r.strip_prefix(' ').unwrap_or(r))
                    })
                    .map(Block::Quote)
                } else if let Some(marker) = Marker::of(body) {
                    self.list(marker)
                } else if let Some(columns) = self.table_here() {
                    let head = self.bump()?.text;
                    self.bump();
                    if self.headings_only {
                        self.skip_while(|l| l.as_bytes().contains(&b'|'));
                        None
                    } else {
                        let mut rows = vec![head];
                        while let Some(l) = self.peek()
                            && l.text.as_bytes().contains(&b'|')
                        {
                            rows.push(l.text);
                            self.bump();
                        }
                        Some(Block::Table(columns, rows))
                    }
                } else {
                    self.paragraph()
                }
            };
            if let Some(block) = block {
                return Some(block);
            }
        }
    }
}

struct Marker {
    kind: u8,
    number: Option<u32>,
    len: usize,
}

impl Marker {
    fn of(body: &str) -> Option<Self> {
        let b = body.as_bytes();
        let &first = b.first()?;
        let sep = |at: usize| matches!(b.get(at), None | Some(b' ' | b'\t'));
        if matches!(first, b'-' | b'*' | b'+') {
            return sep(1).then_some(Self {
                kind: first,
                number: None,
                len: 1,
            });
        }
        let d = first
            .is_ascii_digit()
            .then(|| b.iter().take_while(|c| c.is_ascii_digit()).count())?;
        let &kind = (d <= 9).then(|| b.get(d)).flatten()?;
        (matches!(kind, b'.' | b')') && sep(d + 1)).then(|| Self {
            kind,
            number: body[..d].parse().ok(),
            len: d + 1,
        })
    }
}

#[inline]
fn strip_task(s: &str) -> (Option<bool>, &str) {
    for (k, done) in [("[ ]", false), ("[x]", true), ("[X]", true)] {
        if let Some(r) = s.strip_prefix(k)
            && (r.is_empty() || r.starts_with([' ', '\t']))
        {
            return (Some(done), r.trim_start());
        }
    }
    (None, s)
}

pub(super) fn bare(line: &str) -> Option<&str> {
    let mut body = trim_fast(line);
    for _ in 0..DEPTH {
        if is_rule(body) || fence(body).is_some() || underline(body).is_some() {
            return None;
        }
        body = if let Some((_, text)) = heading(body) {
            return Some(text);
        } else if let Some(rest) = body.strip_prefix('>') {
            rest.trim_start()
        } else if let Some(m) = Marker::of(body) {
            strip_task(body[m.len..].trim_start()).1
        } else {
            break;
        };
    }
    Some(body.trim_matches(['|', ' ']))
}

#[inline]
pub(super) fn trim_fast(s: &str) -> &str {
    let b = s.as_bytes();
    if let (Some(&f), Some(&l)) = (b.first(), b.last())
        && (0x21..0x80).contains(&f)
        && (0x21..0x80).contains(&l)
    {
        return s;
    }
    s.trim()
}

#[inline]
pub(super) fn is_blank(line: &str) -> bool {
    let b = line.as_bytes();
    b.is_empty() || (!(0x21..0x80).contains(&b[0]) && line.trim().is_empty())
}

#[inline]
fn ws_advance(line: &str, max_cols: usize) -> (usize, usize) {
    let mut cols = 0;
    for (at, b) in line.bytes().enumerate() {
        if cols >= max_cols || !matches!(b, b' ' | b'\t') {
            return (cols, at);
        }
        cols += if b == b' ' { 1 } else { 4 - cols % 4 };
    }
    (cols, line.len())
}

#[inline]
pub(super) fn indent(line: &str) -> usize {
    if !matches!(line.as_bytes().first(), Some(b' ' | b'\t')) {
        0
    } else {
        ws_advance(line, usize::MAX).0
    }
}

fn pop_blank_tail(lines: &mut Vec<Line<'_>>, min: usize) {
    while lines.len() > min && lines.last().is_some_and(|l| is_blank(l.text)) {
        lines.pop();
    }
}

fn outdent(line: &str, cols: usize) -> &str {
    &line[ws_advance(line, cols).1..]
}

fn join(lines: &[Line<'_>]) -> String {
    let mut out = Vec::with_capacity(lines.len());
    lines.iter().for_each(|l| out.push(l.text));
    out.join("\n")
}

#[inline]
pub(super) fn fence(body: &str) -> Option<(u8, usize)> {
    let &mark = body
        .as_bytes()
        .first()
        .filter(|b| matches!(b, b'`' | b'~'))?;
    let w = body.bytes().take_while(|b| *b == mark).count();
    (w >= 3 && (mark == b'~' || !body.as_bytes()[w..].contains(&b'`'))).then_some((mark, w))
}

#[inline]
pub(super) fn heading(body: &str) -> Option<(u8, &str)> {
    if !body.starts_with('#') {
        return None;
    }
    let level = body.bytes().take_while(|&b| b == b'#').count();
    let rest = &body[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim();
    let open = text.trim_end_matches('#');
    let clean = if open.is_empty() || open.ends_with([' ', '\t']) {
        open.trim_end()
    } else {
        text
    };
    Some((level as u8, clean))
}

#[inline]
fn underline(body: &str) -> Option<u8> {
    let b = body.as_bytes();
    match *b.first().filter(|_| b.len() >= 2)? {
        b'=' if b.iter().all(|&c| c == b'=') => Some(1),
        b'-' if b.iter().all(|&c| c == b'-') => Some(2),
        _ => None,
    }
}

#[inline]
fn is_rule(body: &str) -> bool {
    let Some(&mark) = body
        .as_bytes()
        .first()
        .filter(|b| matches!(b, b'-' | b'*' | b'_'))
    else {
        return false;
    };
    body.bytes().all(|b| b == mark || matches!(b, b' ' | b'\t'))
        && body.bytes().filter(|&b| b == mark).count() >= 3
}

#[inline]
fn next_pipe(bytes: &[u8], mut i: usize) -> (usize, bool) {
    let mut esc = false;
    while i < bytes.len() {
        if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b'|') {
            (esc, i) = (true, i + 2);
        } else if bytes[i] == b'|' {
            return (i, esc);
        } else {
            i += 1;
        }
    }
    (bytes.len(), esc)
}

pub(super) fn visit_cells<'a>(line: &'a str, mut visit: impl FnMut(Cow<'a, str>) -> bool) {
    let line = trim_fast(line);
    let line = line.strip_prefix('|').unwrap_or(line);
    let (bytes, mut start) = (line.as_bytes(), 0);
    loop {
        let (end, esc) = next_pipe(bytes, start);
        let raw = trim_fast(&line[start..end]);
        let cell = if esc {
            Cow::Owned(raw.replace("\\|", "|"))
        } else {
            Cow::Borrowed(raw)
        };
        if !visit(cell) || end + 1 >= bytes.len() {
            return;
        }
        start = end + 1;
    }
}

#[inline]
fn strip_ends(s: &str, ch: char) -> &str {
    let s = s.strip_prefix(ch).unwrap_or(s);
    s.strip_suffix(ch).unwrap_or(s)
}

fn table_columns(head: &str, rule: &str) -> Option<usize> {
    if !head.as_bytes().contains(&b'|') || !rule.as_bytes().contains(&b'-') {
        return None;
    }
    let mut cols = 0usize;
    for raw in strip_ends(trim_fast(rule), '|').split('|') {
        cols += 1;
        let c = strip_ends(trim_fast(raw), ':');
        if cols > COLUMNS || c.is_empty() || !c.bytes().all(|b| b == b'-') {
            return None;
        }
    }
    let line = trim_fast(head);
    let (bytes, mut head_cols, mut i) = (line.strip_prefix('|').unwrap_or(line).as_bytes(), 0, 0);
    loop {
        let (end, _) = next_pipe(bytes, i);
        head_cols += 1;
        if head_cols > cols {
            return None;
        }
        if end + 1 >= bytes.len() {
            break;
        }
        i = end + 1;
    }
    (head_cols == cols).then_some(cols)
}
