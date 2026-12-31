//! Splits a note into blocks. Inline marks are left to `inline`.
//!
//! Follows CommonMark with two choices that suit notes: a list ends at the
//! first line that is not indented, and so does a quote at the first line
//! without its mark.

/// Wider tables are shown as text, so a short row cannot stand for many cells.
const COLUMNS: usize = 32;
/// Quotes and lists nested deeper are shown as text.
pub(super) const DEPTH: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(super) struct Line<'a> {
    pub text: &'a str,
    /// Where the line starts in the note, or where its text does once a list
    /// or quote mark was cut off.
    pub offset: usize,
}

#[derive(Debug)]
pub(super) struct Item<'a> {
    pub task: Option<bool>,
    pub lines: Vec<Line<'a>>,
}

#[derive(Debug)]
pub(super) enum Block<'a> {
    Heading {
        level: u8,
        text: String,
        offset: usize,
    },
    Text(String),
    Code(String),
    Quote(Vec<Line<'a>>),
    List {
        /// First number of an ordered list.
        start: Option<u32>,
        items: Vec<Item<'a>>,
    },
    /// The first row is the header.
    Table(Vec<Vec<String>>),
    Rule,
}

pub(super) fn lines(source: &str) -> Vec<Line<'_>> {
    let mut found = Vec::new();
    let mut offset = 0;
    while let Some(len) = source[offset..].find(['\n', '\r']) {
        let end = offset + len;
        found.push(Line {
            text: &source[offset..end],
            offset,
        });
        offset = end
            + if source[end..].starts_with("\r\n") {
                2
            } else {
                1
            };
    }
    found.push(Line {
        text: &source[offset..],
        offset,
    });
    found
}

/// Top-level blocks, read one at a time so a title costs only its first lines.
pub(super) struct Blocks<'a> {
    lines: Vec<Line<'a>>,
    at: usize,
}

impl<'a> Blocks<'a> {
    pub fn new(lines: Vec<Line<'a>>) -> Self {
        Self { lines, at: 0 }
    }

    fn peek(&self) -> Option<Line<'a>> {
        self.lines.get(self.at).copied()
    }

    /// Consume lines for as long as `keep` returns text for them.
    fn take(&mut self, keep: impl Fn(&'a str) -> Option<&'a str>) -> Vec<Line<'a>> {
        let mut taken = Vec::new();
        while let Some(line) = self.peek()
            && let Some(text) = keep(line.text)
        {
            taken.push(Line {
                text,
                offset: line.offset + (line.text.len() - text.len()),
            });
            self.at += 1;
        }
        taken
    }

    fn fenced(&mut self, mark: u8, width: usize, indent: usize) -> Block<'a> {
        self.at += 1;
        let body = self.take(|line| {
            let text = line.trim();
            let closes = text.len() >= width && text.bytes().all(|b| b == mark);
            (!closes).then(|| outdent(line, indent))
        });
        self.at += 1;
        Block::Code(join(&body))
    }

    fn list(&mut self, first: Marker) -> Block<'a> {
        let base = indent(self.lines[self.at].text);
        let mut items = Vec::new();
        while let Some(line) = self.peek() {
            let body = line.text.trim_start();
            let Some(marker) = Marker::of(body)
                .filter(|m| m.kind == first.kind && indent(line.text) < base + 2 && !is_rule(body))
            else {
                break;
            };
            self.at += 1;
            let rest = &body[marker.len..];
            let gap = rest.len() - rest.trim_start().len();
            let content = indent(line.text) + marker.len + if gap > 4 { 1 } else { gap.max(1) };
            let mut text = rest.trim_start();
            let task = [("[ ]", false), ("[x]", true), ("[X]", true)]
                .into_iter()
                .find_map(|(mark, done)| {
                    let rest = text.strip_prefix(mark)?;
                    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some((done, rest))
                })
                .map(|(done, rest)| {
                    text = rest.trim_start();
                    done
                });
            let mut lines = vec![Line {
                text,
                offset: line.offset + (line.text.len() - text.len()),
            }];
            lines.extend(self.take(|line| {
                (is_blank(line) || indent(line) >= base + 2).then(|| outdent(line, content))
            }));
            while lines.len() > 1 && lines.last().is_some_and(|l| is_blank(l.text)) {
                lines.pop();
            }
            items.push(Item { task, lines });
        }
        Block::List {
            start: first.number,
            items,
        }
    }

    fn is_table(&self) -> bool {
        let [head, rule, ..] = &self.lines[self.at..] else {
            return false;
        };
        head.text.contains('|') && rule.text.contains('-') && {
            let columns = cells(rule.text);
            columns.len() <= COLUMNS
                && columns.iter().all(|cell| {
                    let cell = cell.strip_prefix(':').unwrap_or(cell);
                    let cell = cell.strip_suffix(':').unwrap_or(cell);
                    !cell.is_empty() && cell.bytes().all(|b| b == b'-')
                })
                && cells(head.text).len() == columns.len()
        }
    }

    fn table(&mut self) -> Block<'a> {
        let head = cells(self.lines[self.at].text);
        self.at += 2;
        let columns = head.len();
        let mut rows = vec![head];
        for line in self.take(|line| line.contains('|').then_some(line)) {
            let mut row = cells(line.text);
            row.truncate(columns);
            rows.push(row);
        }
        Block::Table(rows)
    }

    fn paragraph(&mut self) -> Block<'a> {
        let first = self.lines[self.at];
        let mut text = first.text.trim().to_owned();
        self.at += 1;
        while let Some(line) = self.peek() {
            let body = line.text.trim();
            if body.is_empty() {
                break;
            }
            if indent(line.text) < 4 {
                if let Some(level) = underline(body) {
                    self.at += 1;
                    return Block::Heading {
                        level,
                        text: text.replace('\n', " "),
                        offset: first.offset,
                    };
                }
                // "2026. " at the start of a wrapped line is not a list.
                let item = Marker::of(body)
                    .is_some_and(|m| body.len() > m.len && m.number.is_none_or(|n| n == 1));
                if item
                    || is_rule(body)
                    || body.starts_with('>')
                    || heading(body).is_some()
                    || fence(body).is_some()
                    || self.is_table()
                {
                    break;
                }
            }
            text.push('\n');
            text.push_str(body);
            self.at += 1;
        }
        Block::Text(text)
    }
}

impl<'a> Iterator for Blocks<'a> {
    type Item = Block<'a>;

    fn next(&mut self) -> Option<Block<'a>> {
        self.take(|line| is_blank(line).then_some(line));
        let line = self.peek()?;
        let indent = indent(line.text);
        if indent >= 4 {
            let mut body = self
                .take(|line| (is_blank(line) || self::indent(line) >= 4).then(|| outdent(line, 4)));
            while body.last().is_some_and(|l| is_blank(l.text)) {
                body.pop();
            }
            return Some(Block::Code(join(&body)));
        }
        let body = line.text.trim();
        Some(if let Some((mark, width)) = fence(body) {
            self.fenced(mark, width, indent)
        } else if let Some((level, text)) = heading(body) {
            self.at += 1;
            Block::Heading {
                level,
                text: text.to_owned(),
                offset: line.offset,
            }
        } else if is_rule(body) {
            self.at += 1;
            Block::Rule
        } else if body.starts_with('>') {
            Block::Quote(self.take(|line| {
                let rest = line.trim_start().strip_prefix('>')?;
                Some(rest.strip_prefix(' ').unwrap_or(rest))
            }))
        } else if let Some(marker) = Marker::of(body) {
            self.list(marker)
        } else if self.is_table() {
            self.table()
        } else {
            self.paragraph()
        })
    }
}

struct Marker {
    kind: u8,
    number: Option<u32>,
    len: usize,
}

impl Marker {
    fn of(body: &str) -> Option<Self> {
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        let kind = *body.as_bytes().get(digits)?;
        let known = match digits {
            0 => matches!(kind, b'-' | b'*' | b'+'),
            1..=9 => matches!(kind, b'.' | b')'),
            _ => false,
        };
        let len = digits + 1;
        (known && matches!(body.as_bytes().get(len), None | Some(b' ' | b'\t'))).then(|| Self {
            kind,
            number: body[..digits].parse().ok(),
            len,
        })
    }
}

/// The first text of a note without a heading, with block marks removed.
pub(super) fn bare(line: &str) -> Option<&str> {
    let mut body = line.trim();
    for _ in 0..DEPTH {
        if is_rule(body) || fence(body).is_some() || underline(body).is_some() {
            return None;
        }
        body = if let Some((_, text)) = heading(body) {
            return Some(text);
        } else if let Some(rest) = body.strip_prefix('>') {
            rest.trim_start()
        } else if let Some(marker) = Marker::of(body) {
            let rest = body[marker.len..].trim_start();
            ["[ ] ", "[x] ", "[X] "]
                .iter()
                .find_map(|mark| rest.strip_prefix(mark))
                .unwrap_or(rest)
        } else {
            break;
        };
    }
    Some(body.trim_matches(['|', ' ']))
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// Columns of leading white space, a tab reaching the next multiple of four.
fn indent(line: &str) -> usize {
    let mut columns = 0;
    for byte in line.bytes() {
        match byte {
            b' ' => columns += 1,
            b'\t' => columns += 4 - columns % 4,
            _ => break,
        }
    }
    columns
}

/// Remove up to `columns` of leading white space.
fn outdent(line: &str, columns: usize) -> &str {
    let mut seen = 0;
    for (at, byte) in line.bytes().enumerate() {
        if seen >= columns || !matches!(byte, b' ' | b'\t') {
            return &line[at..];
        }
        seen += if byte == b' ' { 1 } else { 4 - seen % 4 };
    }
    ""
}

fn join(lines: &[Line<'_>]) -> String {
    let mut text = String::new();
    for (at, line) in lines.iter().enumerate() {
        if at > 0 {
            text.push('\n');
        }
        text.push_str(line.text);
    }
    text
}

fn fence(body: &str) -> Option<(u8, usize)> {
    let mark = body.bytes().next().filter(|b| matches!(b, b'`' | b'~'))?;
    let width = body.bytes().take_while(|b| *b == mark).count();
    (width >= 3 && (mark == b'~' || !body[width..].contains('`'))).then_some((mark, width))
}

fn heading(body: &str) -> Option<(u8, &str)> {
    let level = body.bytes().take_while(|b| *b == b'#').count();
    let rest = &body[level..];
    if !(1..=6).contains(&level) || !(rest.is_empty() || rest.starts_with([' ', '\t'])) {
        return None;
    }
    let text = rest.trim();
    let open = text.trim_end_matches('#');
    let closed = open.is_empty() || open.ends_with([' ', '\t']);
    Some((level as u8, if closed { open.trim_end() } else { text }))
}

/// One mark alone is more likely a list item being typed.
fn underline(body: &str) -> Option<u8> {
    let all = |mark| body.len() >= 2 && body.bytes().all(|b| b == mark);
    if all(b'=') {
        Some(1)
    } else {
        all(b'-').then_some(2)
    }
}

fn is_rule(body: &str) -> bool {
    let mark = body.bytes().next();
    matches!(mark, Some(b'-' | b'*' | b'_'))
        && body
            .bytes()
            .all(|b| Some(b) == mark || matches!(b, b' ' | b'\t'))
        && body.bytes().filter(|b| Some(*b) == mark).count() >= 3
}

fn cells(line: &str) -> Vec<String> {
    let line = line.trim();
    let line = line.strip_prefix('|').unwrap_or(line);
    let mut cells = vec![String::new()];
    let mut chars = line.chars().peekable();
    while let Some(char) = chars.next() {
        let cell = match (char, chars.peek()) {
            ('\\', Some('|')) => {
                chars.next();
                '|'
            }
            // A closing bar does not open another cell.
            ('|', None) => break,
            ('|', _) => {
                cells.push(String::new());
                continue;
            }
            _ => char,
        };
        if let Some(last) = cells.last_mut() {
            last.push(cell);
        }
    }
    for cell in &mut cells {
        *cell = cell.trim().to_owned();
    }
    cells
}
