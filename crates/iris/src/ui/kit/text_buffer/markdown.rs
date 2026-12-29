//! Preserve source bytes for persistence, clipboard, undo and platform IME.
//! Only the visual layout uses compact notebook references.
use super::*;
use pulldown_cmark::{Event, Parser, Tag};

pub(in crate::ui) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(in crate::ui) fn time_link(url: &str) -> Option<(u64, Option<String>)> {
    let raw = url.strip_prefix("#t=")?;
    let (ms, key) = raw
        .split_once("&media=")
        .map_or((raw, None), |(ms, k)| (ms, Some(k)));
    if key.is_some_and(|k| !valid_digest(k)) || !ms.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((ms.parse().ok()?, key.map(str::to_owned)))
}

pub(in crate::ui) fn compact_timestamp(label: &str) -> String {
    let Some((clock, millis)) = label.split_once('.') else {
        return label.to_owned();
    };
    let Some((hours, rest)) = clock.split_once(':') else {
        return label.to_owned();
    };
    let Some((minutes, seconds)) = rest.split_once(':') else {
        return label.to_owned();
    };
    if hours.len() < 2
        || minutes.len() != 2
        || seconds.len() != 2
        || millis.len() != 3
        || ![hours, minutes, seconds, millis]
            .iter()
            .all(|part| part.bytes().all(|b| b.is_ascii_digit()))
        || minutes >= "60"
        || seconds >= "60"
    {
        return label.to_owned();
    }
    clock.strip_prefix("00:").unwrap_or(clock).to_owned()
}

pub(in crate::ui) fn digest(bytes: &[u8]) -> String {
    iris_core::text::hex_encode(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

#[derive(PartialEq)]
struct Token {
    source: Range<usize>,
    shown: Range<usize>,
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(in crate::ui) struct Style {
    pub bold: bool,
    pub italic: bool,
    pub accent: bool,
    pub timestamp: bool,
    pub muted: bool,
    pub strike: bool,
    pub code: bool,
    pub heading: u8,
}
mod frame;
pub(in crate::ui) use frame::{Align, Crop, Frame, Picture, image_bytes, read_jpeg};
#[derive(Default)]
pub(in crate::ui) struct Projection {
    pub(in crate::ui) shown: String,
    // Caret positions that reveal exactly the same Markdown delimiters.
    pub(super) stable: Range<usize>,
    tokens: Vec<Token>,
    pub(in crate::ui) frames: Vec<Frame>,
    pub(in crate::ui) styles: Vec<(Range<usize>, Style)>,
}

impl Projection {
    fn new(text: &str, caret: usize) -> Self {
        let active = text[..caret].rfind('\n').map_or(0, |p| p + 1)
            ..text[caret..].find('\n').map_or(text.len(), |p| caret + p);
        let mut before = 0;
        let mut after = text.len();
        let mut view = Self::default();
        let mut last = 0;
        let mut style = Style::default();
        let mut stack = Vec::new();
        for (event, mut range) in Parser::new_ext(
            text,
            pulldown_cmark::Options::ENABLE_TASKLISTS
                | pulldown_cmark::Options::ENABLE_STRIKETHROUGH,
        )
        .into_offset_iter()
        {
            match &event {
                Event::Start(tag) => {
                    stack.push(style);
                    match tag {
                        Tag::Heading { level, .. } => {
                            style.heading = *level as u8;
                            style.bold = true;
                        }
                        Tag::Strong => style.bold = true,
                        Tag::Emphasis => style.italic = true,
                        Tag::Link { .. } => style.accent = true,
                        Tag::CodeBlock(_) => style.code = true,
                        Tag::Strikethrough => style.strike = true,
                        Tag::BlockQuote(_) => style.muted = true,
                        _ => {}
                    }
                }
                Event::End(_) => style = stack.pop().unwrap_or_default(),
                Event::Text(_) | Event::Code(_) if range.start >= last && !range.is_empty() => {
                    let mut current = style;
                    current.code |= matches!(event, Event::Code(_));
                    if current.bold
                        || current.italic
                        || current.accent
                        || current.muted
                        || current.code
                        || current.strike
                    {
                        view.styles.push((
                            view.shown.len() + range.start - last
                                ..view.shown.len() + range.end - last,
                            current,
                        ));
                    }
                }
                _ => {}
            }
            // Reveal native delimiters only in the paragraph being edited.
            let marker = match event {
                Event::Start(Tag::Emphasis) => Some((true, 1)),
                Event::End(pulldown_cmark::TagEnd::Emphasis) => Some((false, 1)),
                Event::Start(Tag::Strong | Tag::Strikethrough) => Some((true, 2)),
                Event::End(
                    pulldown_cmark::TagEnd::Strong | pulldown_cmark::TagEnd::Strikethrough,
                ) => Some((false, 2)),
                _ => None,
            };
            if let Some((open, n)) = marker {
                if range.len() <= 2 * n {
                    continue;
                }
                if range.end <= active.start {
                    before = before.max(range.end);
                } else if range.start >= active.end {
                    after = after.min(range.start);
                } else {
                    before = active.start;
                    after = active.end;
                    continue;
                }
                if open {
                    range.end = range.start + n
                } else {
                    range.start = range.end - n
                }
                if range.start < last
                    || !text.is_char_boundary(range.start)
                    || !text.is_char_boundary(range.end)
                    || !text[range.clone()]
                        .bytes()
                        .all(|c| matches!(c, b'*' | b'_' | b'~'))
                {
                    continue;
                }
                view.shown.push_str(&text[last..range.start]);
                last = range.end;
                let pos = view.shown.len();
                view.tokens.push(Token {
                    source: range,
                    shown: pos..pos,
                });
                continue;
            }
            if range.start < last {
                continue;
            }
            let raw = &text[range.clone()];
            let mut timestamp = false;
            let label = match event {
                Event::Start(Tag::Item)
                    if raw.starts_with("- ") || raw.starts_with("* ") || raw.starts_with("+ ") =>
                {
                    if raw
                        .get(2..)
                        .is_some_and(|r| ["[ ] ", "[x] ", "[X] "].iter().any(|s| r.starts_with(s)))
                    {
                        range.end = range.start + 6;
                        if raw.as_bytes()[3] == b' ' {
                            "☐ ".into()
                        } else {
                            "☑ ".into()
                        }
                    } else {
                        range.end = range.start + 2;
                        "• ".into()
                    }
                }
                Event::Start(Tag::BlockQuote(_)) if raw.starts_with("> ") => {
                    range.end = range.start + 2;
                    "│ ".into()
                }
                Event::Start(Tag::Heading { .. })
                    if raw.starts_with('#') && raw.trim_start_matches('#').starts_with(' ') =>
                {
                    range.end = range.start + raw.len() - raw.trim_start_matches('#').len() + 1;
                    "▎".into()
                }

                Event::Start(Tag::Image {
                    dest_url, title, ..
                }) if let Some(frame) = Frame::parse(
                    raw,
                    &dest_url,
                    &title,
                    view.shown.len() + range.start - last,
                ) =>
                {
                    let label = if frame.caption.is_empty() {
                        "▧ 视频帧".to_string()
                    } else {
                        frame.caption.clone()
                    };
                    if (range.start == 0 || text[..range.start].ends_with('\n'))
                        && (range.end == text.len() || text[range.end..].starts_with('\n'))
                    {
                        view.frames.push(frame);
                    }
                    label
                }
                Event::Start(Tag::Link { dest_url, .. }) if time_link(&dest_url).is_some() => {
                    let Some(label) = raw
                        .strip_prefix('[')
                        .and_then(|s| s.strip_suffix(&format!("]({dest_url})")))
                    else {
                        continue;
                    };
                    if label.is_empty()
                        || !label
                            .bytes()
                            .all(|b| b.is_ascii_digit() || matches!(b, b':' | b'.'))
                    {
                        continue;
                    }
                    timestamp = true;
                    compact_timestamp(label)
                }
                _ => continue,
            };
            view.shown.push_str(&text[last..range.start]);
            let start = view.shown.len();
            view.shown.push_str(&label);
            last = range.end;
            view.styles.push((
                start..view.shown.len(),
                Style {
                    timestamp,
                    accent: style.accent,
                    muted: !style.accent,
                    heading: style.heading,
                    bold: style.bold,
                    ..Default::default()
                },
            ));
            view.tokens.push(Token {
                source: range,
                shown: start..view.shown.len(),
            });
        }
        view.shown.push_str(&text[last..]);
        // Only entering or leaving a line with emphasis changes the projection.
        // Find the two nearest such lines once, including multi-line spans.
        if before > 0 {
            before += text[before..active.start].find('\n').map_or(0, |i| i + 1);
        }
        if after < text.len() {
            after = active.end + text[active.end..after].rfind('\n').unwrap_or(0);
        }
        view.stable = before..after + 1;
        view
    }

    pub(super) fn display(&self, pos: usize) -> usize {
        let n = self.tokens.partition_point(|t| t.source.start < pos);
        if n == 0 {
            return pos;
        }
        let t = &self.tokens[n - 1];
        t.shown.end + pos.saturating_sub(t.source.end)
    }

    pub(super) fn source(&self, pos: usize) -> usize {
        let n = self.tokens.partition_point(|t| t.shown.start < pos);
        if n == 0 {
            return pos;
        }
        let t = &self.tokens[n - 1];
        if pos < t.shown.end && pos - t.shown.start < t.shown.end - pos {
            return t.source.start;
        }
        t.source.end + pos.saturating_sub(t.shown.end)
    }

    pub(super) fn snap_boundary(view: Option<&Self>, pos: usize, forward: bool) -> usize {
        view.and_then(|v| v.inside(pos)).map_or(pos, |t| {
            if forward {
                t.source.end
            } else {
                t.source.start
            }
        })
    }

    fn token(&self, display: usize) -> Option<&Token> {
        let t = self
            .tokens
            .get(self.tokens.partition_point(|t| t.shown.end <= display))?;
        t.shown.contains(&display).then_some(t)
    }

    pub(in crate::ui) fn token_at(&self, display: usize) -> Option<Range<usize>> {
        self.token(display).map(|t| t.source.clone())
    }

    fn inside(&self, pos: usize) -> Option<&Token> {
        self.tokens
            .get(self.tokens.partition_point(|t| t.source.end <= pos))
            .filter(|t| t.source.start < pos)
    }
}

impl TextInputState {
    pub(in crate::ui) fn is_markdown(&self) -> bool {
        self.area
            .as_ref()
            .is_some_and(|a| a.markdown && !a.read_only)
            && !self.secret.get()
    }

    #[cfg(test)]
    fn markdown_styles(&self) -> Vec<(Range<usize>, Style)> {
        self.projection()
            .map(|v| v.styles.clone())
            .unwrap_or_default()
    }
    pub(in crate::ui) fn projection(&self) -> Option<&Rc<Projection>> {
        if !self.is_markdown() || self.area.as_ref()?.source_mode {
            return None;
        }
        let view = self
            .projection
            .get_or_init(|| Rc::new(Projection::new(&self.content, self.caret())));
        // An external selection or composition may target part of a reference.
        if view.inside(self.selected_range.start).is_some()
            || view.inside(self.selected_range.end).is_some()
        {
            return None;
        }
        Some(view)
    }
}

#[derive(Clone, Copy)]
pub(in crate::ui) enum Format {
    Bold,
    Italic,
    Code,
    Heading,
    List,
    Task,
    Quote,
    Title,
    Subtitle,
    Numbered,
    Strike,
    Link,
    Fence,
    Rule,
    Table,
    Callout,
    Math,
}
pub(in crate::ui) const FORMATS: [(&str, Format, &str, &str); 12] = [
    ("#", Format::Title, "大标题", "Heading 1"),
    ("##", Format::Heading, "标题", "Heading 2"),
    ("###", Format::Subtitle, "小标题", "Heading 3"),
    ("[ ]", Format::Task, "待办", "Task"),
    ("-", Format::List, "列表", "List"),
    ("1.", Format::Numbered, "编号", "Numbered list"),
    (">", Format::Quote, "引用", "Quote"),
    ("|", Format::Table, "表格", "Table"),
    ("```", Format::Fence, "代码块", "Code block"),
    ("!", Format::Callout, "提示", "Callout"),
    ("$", Format::Math, "公式", "Equation"),
    ("—", Format::Rule, "分隔线", "Divider"),
];

impl TextInputState {
    // A transcript or capture can arrive while the editor is hidden.
    // Preserve the selected passage and undo back to the original selection.
    pub(in crate::ui) fn insert_note_after_selection(
        &mut self,
        version: (u64, u64),
        range: Range<usize>,
        value: &str,
    ) -> bool {
        if !self.is_markdown()
            || self.marked_range.is_some()
            || self.selected_range != range
            || version.1 == 0
            || self
                .area
                .as_ref()
                .is_none_or(|area| area.version() != version || value.len() > area.limit)
        {
            return false;
        }
        let clean = normalize_text(value, self.multiline_limit(), false);
        !clean.is_empty() && self.edit(range.end..range.end, &clean, false)
    }

    // The disk bytes are already validated, and must not go through paste
    // normalization. Reopening a conflicted note is undoable as one edit.
    pub(in crate::ui) fn reload_markdown(&mut self, text: &str) -> bool {
        if !self.is_markdown()
            || self.marked_range.is_some()
            || self.area.as_ref().is_none_or(|a| a.revision == u64::MAX)
            || !self.edit(0..self.content.len(), text, false)
        {
            return false;
        }
        let area = self.area.as_mut().unwrap();
        area.revision = area.revision.max(1);
        area.clear_frame_selection();
        true
    }

    pub(in crate::ui) fn selected_frame(&self) -> Option<&Frame> {
        if self.selected_range.is_empty() {
            return None;
        }
        let view = self.projection()?;
        let offset = view.display(self.selected_range.start);
        let frames = &view.frames;
        let index = frames.binary_search_by_key(&offset, |f| f.offset).ok()?;
        (view.token_at(offset)? == self.selected_range).then(|| &frames[index])
    }
    pub(in crate::ui) fn toggle_task(&mut self, display: usize, painted: &Projection) -> bool {
        let Some(token) = painted.token(display) else {
            return false;
        };
        let Some(current) = self.projection() else {
            return false;
        };
        // Typing after a checkbox may precede the next paint. Accept the hit
        // only if the source span, displayed position and check state survived.
        if !std::ptr::eq(current.as_ref(), painted)
            && (current.token(display) != Some(token)
                || current.shown.get(..token.shown.end) != painted.shown.get(..token.shown.end))
        {
            return false;
        }
        let raw = &self.content[token.source.clone()];
        if !matches!(raw.get(2..), Some("[ ] " | "[x] " | "[X] ")) {
            return false;
        }
        let pos = token.source.start + 3;
        let selected = self.selected_range.clone();
        let reversed = self.selection_reversed;
        self.replace_utf8(
            pos..pos + 1,
            if raw.as_bytes()[3] == b' ' { "x" } else { " " },
        );
        self.selected_range = selected;
        self.selection_reversed = reversed;
        true
    }
    pub(in crate::ui) fn inline_timestamp(
        &self,
        token: Range<usize>,
    ) -> Option<(u64, Option<String>)> {
        let raw = self.content.get(token)?;
        if !raw.starts_with('[') {
            return None;
        }
        time_link(raw.split_once("](")?.1.strip_suffix(')')?)
    }
    pub(in crate::ui) fn timestamp_at(&self, display: usize) -> Option<(u64, Option<String>)> {
        let view = self.projection()?;
        let token = view.token_at(display)?;
        let raw = if self.content[token.clone()].starts_with("![") {
            let prior = view.tokens.get(
                view.tokens
                    .partition_point(|t| t.source.end <= token.start)
                    .checked_sub(1)?,
            )?;
            if !self.content[prior.source.end..token.start]
                .trim()
                .is_empty()
            {
                return None;
            }
            &self.content[prior.source.clone()]
        } else {
            &self.content[token]
        };
        time_link(raw.split_once("](")?.1.strip_suffix(')')?)
    }

    fn in_code_block(&self, pos: usize) -> bool {
        Parser::new(&self.content)
            .into_offset_iter()
            .take_while(|(_, r)| r.start <= pos)
            .any(|(e, r)| matches!(e, Event::Start(Tag::CodeBlock(_))) && r.end >= pos)
    }
    pub(in crate::ui) fn slash_menu(&self) -> Option<usize> {
        let a = self.area.as_ref()?;
        let pos = self.caret();
        (self.is_markdown()
            && !a.source_mode
            && self.selected_range.is_empty()
            && self.marked_range.is_none()
            && (self.content[..pos] == *"/" || self.content[..pos].ends_with("\n/"))
            && (pos == self.content.len() || self.content[pos..].starts_with('\n'))
            && !self.in_code_block(pos))
        .then_some(a.slash_index)
    }
    pub(in crate::ui) fn slash_key(&mut self, key: &str) {
        let Some(index) = self.slash_menu() else {
            return;
        };
        match key {
            "enter" => self.format_markdown(FORMATS[index].1),
            "escape" => self.backspace(),
            _ => {
                self.area.as_mut().unwrap().slash_index = if key == "up" {
                    (index + FORMATS.len() - 1) % FORMATS.len()
                } else {
                    (index + 1) % FORMATS.len()
                }
            }
        }
    }
}

fn prefix(line: &str) -> Option<(&str, String)> {
    let body = line.trim_start_matches([' ', '\t']);
    let indent = &line[..line.len() - body.len()];
    let (marker, next) = if let Some(marker) =
        ["- [ ] ", "- [x] ", "- [X] ", "- ", "* ", "+ ", "> "]
            .into_iter()
            .find(|s| body.starts_with(s))
    {
        (
            marker,
            if marker.len() > 2 { "- [ ] " } else { marker }.to_owned(),
        )
    } else {
        let (digits, _) = body.split_once(". ")?;
        if digits.len() > 9 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let n = digits.parse::<u32>().ok()?;
        (&body[..digits.len() + 2], format!("{}. ", n + 1))
    };
    Some((
        &line[..indent.len() + marker.len()],
        format!("{indent}{next}"),
    ))
}

impl TextInputState {
    pub(in crate::ui) fn find_text(
        &mut self,
        needle: &str,
        replacement: Option<&str>,
        back: bool,
    ) -> bool {
        if needle.is_empty() || !self.is_markdown() || self.marked_range.is_some() {
            return false;
        }
        let view = self.projection();
        let mut hits = self
            .content
            .match_indices(needle)
            .filter_map(|(i, _)| {
                let end = i + needle.len();
                if let Some(view) = view
                    && view
                        .tokens
                        .get(view.tokens.partition_point(|t| t.source.end <= i))
                        .is_some_and(|t| t.source.start < end)
                {
                    return None;
                }
                Some(i..end)
            })
            .peekable();
        let Some(first) = hits.peek().cloned() else {
            return false;
        };
        if let Some(replace) = replacement {
            let mut text = String::new();
            let mut offset = 0;
            let limit = self.area.as_ref().unwrap().limit;
            for hit in hits {
                if text.len() + hit.start - offset + replace.len() > limit {
                    return false;
                }
                text.push_str(&self.content[offset..hit.start]);
                text.push_str(replace);
                offset = hit.end;
            }
            text.push_str(&self.content[offset..]);
            if !self.permits(text.len()) {
                return false;
            }
            self.replace_utf8(0..self.content.len(), &text);
            self.move_to(first.start + replace.len(), false);
        } else {
            let found = if back {
                let mut prev = None;
                let mut last = first;
                for r in hits {
                    if r.end <= self.selected_range.start {
                        prev = Some(r.clone())
                    }
                    last = r;
                }
                prev.unwrap_or(last)
            } else {
                hits.find(|r| r.start >= self.selected_range.end)
                    .unwrap_or(first)
            };
            self.select(found.start, found.end);
        }
        self.area.as_ref().unwrap().scroll.reveal.set(true);
        true
    }

    pub(in crate::ui) fn smart_input(&mut self, s: &str) -> bool {
        if !self.is_markdown()
            || self.marked_range.is_some()
            || self.area.as_ref().is_some_and(|a| a.source_mode)
        {
            return false;
        }
        let range = self.selected_range.clone();
        let pos = range.start;
        let left = &self.content[..pos];
        let right = &self.content[range.end..];
        if s == " "
            && range.is_empty()
            && (left == "[]" || left.ends_with("\n[]"))
            && !self.in_code_block(pos)
        {
            self.replace_utf8(pos - 2..pos, "- [ ] ");
            return true;
        }
        if range.is_empty()
            && matches!(s, ")" | "]" | "}" | "）" | "】" | "”" | "」" | "`" | "\"")
            && right.starts_with(s)
        {
            self.move_to(pos + s.len(), false);
            return true;
        }
        let other = match s {
            "(" => ")",
            "[" => "]",
            "{" => "}",
            "（" => "）",
            "【" => "】",
            "“" => "”",
            "「" => "」",
            "\"" => "\"",
            _ => return false,
        };
        if range.is_empty() && right.chars().next().is_some_and(char::is_alphanumeric) {
            return false;
        }
        if self.in_code_block(pos) {
            return false;
        }
        let text = format!("{s}{}{other}", &self.content[range.clone()]);
        if self.permits(self.content.len() - range.len() + text.len()) {
            let selection = pos + s.len()..range.end + s.len();
            self.replace_utf8(range, &text);
            self.selected_range = selection;
        }
        true
    }
    pub(super) fn delete_pair(&mut self) -> bool {
        if !self.is_markdown()
            || !self.selected_range.is_empty()
            || self.area.as_ref().is_some_and(|a| a.source_mode)
        {
            return false;
        }
        let p = self.caret();
        let Some(a) = self.content[..p].chars().next_back() else {
            return false;
        };
        let Some(b) = self.content[p..].chars().next() else {
            return false;
        };
        if !matches!(
            (a, b),
            ('(', ')')
                | ('[', ']')
                | ('{', '}')
                | ('（', '）')
                | ('【', '】')
                | ('“', '”')
                | ('「', '」')
                | ('"', '"')
        ) {
            return false;
        }
        self.replace_utf8(p - a.len_utf8()..p + b.len_utf8(), "");
        true
    }
    pub(in crate::ui) fn markdown_tab(&mut self, back: bool) -> bool {
        if !self.is_markdown() {
            return false;
        }
        let pos = self.caret();
        let start = self.content[..pos].rfind('\n').map_or(0, |n| n + 1);
        let end = pos
            + self.content[pos..]
                .find('\n')
                .unwrap_or(self.content.len() - pos);
        let line = &self.content[start..end];
        if line.starts_with('|') && line.ends_with('|') {
            let top = self.content[..start]
                .split_inclusive('\n')
                .rev()
                .take_while(|s| s.starts_with('|'))
                .fold(start, |a, s| a - s.len());
            let mut offset = top;
            let mut cells = Vec::new();
            for row in self.content[top..]
                .split_inclusive('\n')
                .take_while(|s| s.starts_with('|'))
            {
                let bars = row.match_indices('|').map(|(i, _)| i).collect::<Vec<_>>();
                if !row.contains('-') || !row.chars().all(|c| "| :-\n".contains(c)) {
                    for w in bars.windows(2) {
                        let body = &row[w[0] + 1..w[1]];
                        let a = offset + w[0] + 1 + body.len() - body.trim_start().len();
                        cells.push(a..a + body.trim().len());
                    }
                }
                offset += row.len();
            }
            let next = if back {
                cells
                    .into_iter()
                    .rev()
                    .find(|r| r.end < self.selected_range.start)
            } else {
                cells
                    .into_iter()
                    .find(|r| r.start > self.selected_range.end)
            };
            if let Some(next) = next {
                self.select(next.start, next.end);
            }
            return true;
        }
        if prefix(line).is_none() && !self.in_code_block(pos) {
            return false;
        }
        if back {
            let n = line.len() - line.trim_start_matches(' ').len();
            self.replace_utf8(start..start + n.min(2), "");
            self.move_to(pos.saturating_sub(n.min(2)).max(start), false);
        } else if self.permits(self.content.len() + 2) {
            self.replace_utf8(start..start, "  ");
            self.move_to(pos + 2, false);
        }
        true
    }

    pub(in crate::ui) fn newline(&mut self, plain: bool) {
        if !plain && self.is_markdown() && self.selected_range.is_empty() {
            let pos = self.caret();
            let line = self.content[..pos].rsplit('\n').next().unwrap();
            if line.trim_start().starts_with("```")
                && !self.content[pos..].contains("```")
                && (pos == self.content.len() || self.content[pos..].starts_with('\n'))
                && (pos == line.len() || !self.in_code_block(pos - line.len() - 1))
            {
                if self.permits(self.content.len() + 5) {
                    self.replace_utf8(pos..pos, "\n\n```");
                    self.move_to(pos + 1, false);
                }
                return;
            }
            if let Some((marker, next)) = prefix(line)
                && !self.in_code_block(pos)
            {
                if line == marker
                    && (pos == self.content.len() || self.content[pos..].starts_with('\n'))
                {
                    self.replace_utf8(pos - marker.len()..pos, "");
                } else {
                    self.replace_utf8(pos..pos, &format!("\n{next}"));
                }
                return;
            }
        }
        self.insert_paste("\n");
    }

    pub(in crate::ui) fn format_markdown(&mut self, format: Format) {
        if !self.is_markdown() || self.marked_range.is_some() {
            return;
        }
        let mut range = self.selected_range.clone();
        let slash = self.slash_menu().is_some();
        if slash {
            range.start -= 1;
        }
        let source = &self.content;
        let (text, selection) = match format {
            Format::Link | Format::Fence | Format::Rule | Format::Table | Format::Math => {
                let (before, default, after) = match format {
                    Format::Link => ("[", "链接文字", "](https://)"),
                    Format::Fence => ("```\n", "", "\n```\n"),
                    Format::Rule => ("\n---\n", "", "\n"),
                    Format::Table => ("| ", "主题", " | 笔记 |\n| --- | --- |\n|  |  |\n"),
                    _ => ("$$\n", "", "\n$$\n"),
                };
                let selected = if slash || range.is_empty() {
                    default
                } else {
                    &source[range.clone()]
                };
                let start = range.start + before.len();
                let selection = if matches!(format, Format::Link) && !range.is_empty() && !slash {
                    let offset = start + selected.len() + 2;
                    offset..offset + 8
                } else {
                    start..start + selected.len()
                };
                (format!("{before}{selected}{after}"), selection)
            }
            Format::Bold | Format::Italic | Format::Code | Format::Strike => {
                let marker = match format {
                    Format::Bold => "**",
                    Format::Strike => "~~",
                    Format::Italic => "_",
                    _ => "`",
                };
                let len = marker.len();
                let selected = if slash { "" } else { &source[range.clone()] };
                if source[..range.start].ends_with(marker)
                    && source[range.end..].starts_with(marker)
                {
                    range.start -= len;
                    range.end += len;
                    (
                        selected.to_owned(),
                        range.start..range.start + selected.len(),
                    )
                } else if selected.len() >= 2 * len
                    && selected.starts_with(marker)
                    && selected.ends_with(marker)
                {
                    (
                        selected[len..selected.len() - len].to_owned(),
                        range.start..range.end - 2 * len,
                    )
                } else {
                    (
                        format!("{marker}{selected}{marker}"),
                        range.start + len..range.start + selected.len() + len,
                    )
                }
            }
            _ => {
                let marker = match format {
                    Format::Heading => "## ",
                    Format::Title => "# ",
                    Format::Subtitle => "### ",
                    Format::Numbered => "1. ",
                    Format::List => "- ",
                    Format::Task => "- [ ] ",
                    _ => "> ",
                };
                let caret = slash || range.is_empty();
                range.start = source[..range.start].rfind('\n').map_or(0, |i| i + 1);
                if caret || !source[..range.end].ends_with('\n') {
                    range.end += source[range.end..]
                        .find('\n')
                        .unwrap_or(source.len() - range.end);
                }
                let block = if slash { "" } else { &source[range.clone()] };
                let header = if matches!(format, Format::Callout) {
                    "> [!NOTE]\n"
                } else {
                    ""
                };
                let body = block.strip_prefix(header).unwrap_or(block);
                let remove = block.starts_with(header)
                    && body.starts_with(marker)
                    && body.split_inclusive('\n').all(|l| l.starts_with(marker));
                let mut text = if remove {
                    String::new()
                } else {
                    header.to_owned()
                };
                let block = if remove { body } else { block };
                for line in block.split_inclusive('\n') {
                    if remove {
                        text.push_str(&line[marker.len()..]);
                    } else {
                        text.push_str(marker);
                        text.push_str(line)
                    }
                }
                if block.is_empty() {
                    text.push_str(marker)
                }
                let end = range.start + text.len();
                (text, if caret { end..end } else { range.start..end })
            }
        };
        if self.permits(source.len() - range.len() + text.len()) {
            self.replace_utf8(range, &text);
            self.selected_range = selection;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn note(text: &str) -> TextInputState {
        let mut state = TextInputState::document(text.to_owned(), false, 4096);
        state.area.as_mut().unwrap().markdown = true;
        state
    }
    #[test]
    fn incoming_transcript_never_replaces_hidden_selection_or_edits_a_newer_version() {
        let mut field = note("中文摘录");
        field.area.as_mut().unwrap().revision = 1;
        field.select_all();
        let selection = field.selected_range.clone();
        let version = field.area.as_ref().unwrap().version();
        assert!(!field.insert_note_after_selection(version, 0..0, "new"));
        assert!(field.insert_note_after_selection(version, selection.clone(), "\n> 原文"));
        assert_eq!(field.text(), "中文摘录\n> 原文");
        assert!(field.undo());
        assert_eq!(field.text(), "中文摘录");
        assert_eq!(field.selected_range, selection);
        assert!(!field.insert_note_after_selection(version, selection.clone(), "late"));
        let version = field.area.as_ref().unwrap().version();
        field.area.as_mut().unwrap().limit = field.text().len();
        assert!(!field.insert_note_after_selection(version, selection, "x"));
        assert_eq!(field.text(), "中文摘录");
    }

    #[test]
    fn conflict_reopen_preserves_disk_bytes_and_undo_recovers_the_draft() {
        let mut field = note("本地草稿");
        assert!(field.reload_markdown("外部\r\n修改"));
        assert_eq!(field.text(), "外部\r\n修改");
        let revision = field.area.as_ref().unwrap().revision;
        assert!(field.undo());
        assert!(field.area.as_ref().unwrap().revision > revision);
        assert_eq!(field.text(), "本地草稿");
        field.replace_and_mark_utf16(None, "ma", None);
        assert!(!field.reload_markdown("no"));
        assert!(field.marked_range.is_some());
        let mut unreadable = note("");
        assert!(unreadable.reload_markdown(""));
        assert_eq!(unreadable.area.as_ref().unwrap().revision, 1);
    }

    #[test]
    fn compact_clocks_preserve_source_and_precise_seek_offsets() {
        let raw = "[00:11:40.250](#t=700250)";
        let field = note(raw);
        assert_eq!(field.display_text(), "11:40");
        assert_eq!(field.timestamp_at(2), Some((700250, None)));
        assert_eq!(field.text(), raw);
        assert_eq!(compact_timestamp("01:02:03.432"), "01:02:03");
        assert_eq!(compact_timestamp("101:02:03.432"), "101:02:03");
        for label in ["01:02", "00:90:00.123", "00:01:02.3", "00:00:剧.001"] {
            assert_eq!(compact_timestamp(label), label);
        }
    }

    #[test]
    fn slash_keyboard_and_click_use_the_same_block_actions() {
        assert_eq!(FORMATS.len(), 12);
        let mut field = note("/");
        field.slash_key("up");
        assert_eq!(field.slash_menu(), Some(FORMATS.len() - 1));
        field.slash_key("down");
        assert_eq!(field.slash_menu(), Some(0));
        for (i, (_, action, _, _)) in FORMATS.iter().enumerate() {
            let mut typed = note("/");
            for _ in 0..i {
                typed.slash_key("down");
            }
            typed.slash_key("enter");
            let mut clicked = note("");
            clicked.format_markdown(*action);
            assert_eq!(typed.text(), clicked.text());
            assert!(typed.undo());
            assert_eq!(typed.text(), "/");
        }
        assert!(note("inline /").slash_menu().is_none());
    }

    #[test]
    fn multiline_callout_roundtrip() {
        let mut s = note("甲\n乙");
        s.selected_range = 0..s.text().len();
        s.format_markdown(Format::Callout);
        assert_eq!(s.text(), "> [!NOTE]\n> 甲\n> 乙");
        s.format_markdown(Format::Callout);
        assert_eq!(s.text(), "甲\n乙");
    }
    #[test]
    fn opening_fence_closes_once() {
        for start in ["```rs", "正文\n```rs"] {
            let mut s = note(start);
            s.newline(false);
            assert_eq!(s.text(), format!("{start}\n\n```"));
            assert_eq!(s.caret(), start.len() + 1);
            s.move_end(false);
            s.newline(false);
            assert_eq!(s.text(), format!("{start}\n\n```\n"));
        }
    }
    #[test]
    fn rich_markers_follow_the_editing_line() {
        let mut s = note("**粗体** _斜体_ ~~旧~~\n正文");
        assert_eq!(s.display_text(), "粗体 斜体 旧\n正文");
        let view = s.projection().cloned();
        s.set_cursor_from_display(3, view.as_deref(), false);
        assert_eq!(s.caret(), 5);
        assert_eq!(s.display_text(), s.text());
        s.move_end(false);
        assert_eq!(s.display_text(), "粗体 斜体 旧\n正文");
    }

    #[test]
    fn drag_uses_the_painted_mapping_until_the_next_frame() {
        let mut s = note("**abc**\nuvw");
        let painted = s.projection().cloned();
        let view = painted.as_deref();
        s.set_cursor_from_display(1, view, false);
        assert_eq!(s.display_text(), s.text());
        s.set_cursor_from_display(5, view, true);
        assert_eq!(s.selected_range, 3..9);
        assert_eq!(s.display_range(&s.selected_range, view), 1..5);

        s.select_word_at_display(1, view);
        assert_eq!(s.display_text(), s.text());
        s.select_all();
        assert_eq!(s.display_text(), "abc\nuvw");
    }

    #[test]
    fn crossing_plain_lines_keeps_the_layout_and_reveals_only_active_markers() {
        let text = "**甲**\n# 第一行\n乙🙂\n- [ ] 丙\n_多\n行_\n~~丁~~";
        let mut s = note(text);
        s.move_to(text.find('#').unwrap(), false);
        let previous = s.projection().unwrap().clone();
        s.move_to(text.find('丙').unwrap(), true);
        assert!(Rc::ptr_eq(&previous, s.projection().unwrap()));
        for (pos, _) in text.char_indices().rev().chain(text.char_indices()) {
            s.move_to(pos, false);
            let fresh = Projection::new(text, pos);
            let expected = if fresh.inside(pos).is_some() {
                text
            } else {
                &fresh.shown
            };
            assert_eq!(s.display_text(), expected, "{pos}");
        }
    }

    #[test]
    fn checkbox_hit_survives_trailing_typing_but_not_a_moved_or_changed_task() {
        let mut s = note("A\n- [ ] tas");
        let painted = s.projection().unwrap().clone();
        s.insert_paste("k");
        assert!(s.toggle_task(2, &painted));
        assert_eq!(s.text(), "A\n- [x] task");
        assert!(!s.toggle_task(2, &painted));
        assert!(s.undo());
        s.replace_utf16(Some(0..1), "B");
        assert!(!s.toggle_task(2, &painted));
        s.clear();
        assert!(!s.toggle_task(2, &painted));
    }

    #[test]
    fn task_input_nesting_switch_and_undo() {
        let mut s = note("");
        assert!(s.smart_input("["));
        assert!(s.smart_input("]"));
        assert!(s.smart_input(" "));
        s.insert_paste("复习");
        assert_eq!(s.display_text(), "☐ 复习");
        let view = s.projection().unwrap().clone();
        assert!(s.toggle_task(1, &view));
        assert_eq!(s.text(), "- [x] 复习");
        assert!(s.undo());
        assert!(s.markdown_tab(false));
        assert_eq!(s.text(), "  - [ ] 复习");
        assert!(s.markdown_tab(true));
        assert_eq!(s.text(), "- [ ] 复习");
    }

    #[test]
    fn literal_find_wraps_and_protects_media_references() {
        let mut s = note("23 [00:23](#t=23) 23");
        assert!(s.find_text("23", None, false));
        assert_eq!(s.selected_range, 0..2);
        assert!(s.find_text("23", None, true));
        assert_eq!(s.selected_range.end, s.text().len());
        assert!(s.find_text("23", Some("时间"), false));
        assert_eq!(s.text(), "时间 [00:23](#t=23) 时间");
        assert!(s.undo());
        s.area.as_mut().unwrap().limit = s.text().len();
        assert!(!s.find_text("23", Some("123456"), false));
        assert_eq!(s.text(), "23 [00:23](#t=23) 23");
    }

    #[test]
    fn tab_moves_over_table_divider_and_preserves_utf8() {
        let mut s = note("/");
        s.format_markdown(Format::Table);
        assert_eq!(&s.text()[s.selected_range.clone()], "主题");
        assert!(s.markdown_tab(false));
        assert_eq!(&s.text()[s.selected_range.clone()], "笔记");
        assert!(s.markdown_tab(false));
        s.insert_paste("读书");
        assert!(s.text().ends_with("|  读书|  |\n"));
    }

    #[test]
    fn long_note_reference_offsets_survive_repeated_edits() {
        let line = "# 课程\n\n- [ ] [00:01](#t=1000) **重点**\n\n";
        let raw = line.repeat(2400);
        let mut s = TextInputState::document(raw.clone(), false, iris_api::TEXT_DOCUMENT_BYTES);
        s.area.as_mut().unwrap().markdown = true;
        let now = std::time::Instant::now();
        for _ in 0..5 {
            s.insert_paste("中");
            let end = s.display_text().len();
            let view = s.projection().map(Rc::as_ref);
            assert_eq!(s.content_offset_from_display(end, view), s.text().len());
            assert_eq!(s.display_caret_index(view), end);
        }
        eprintln!(
            "5 edits and projections of {} bytes in {:?}",
            raw.len(),
            now.elapsed()
        );
        assert_eq!(s.text().len(), raw.len() + 15);
    }

    #[test]
    fn resize_selected_frame_roundtrip() {
        let hash = "b".repeat(64);
        let raw = format!("[00:01](#t=1000)\n![视频帧](attachment:{hash})");
        let mut s = note(&raw);
        let view = s.projection().cloned();
        s.select_word_at_display(6, view.as_deref());
        assert_eq!(s.selected_frame().unwrap().picture.percent, 100);
        assert!(s.edit_frame(|f| f.picture.percent = 50));
        assert!(s.text().ends_with(" \"50%\")"));
        assert_eq!(s.selected_frame().unwrap().picture.percent, 50);
        assert_eq!(s.timestamp_at(6), Some((1000, None)));
        assert!(s.undo());
        assert_eq!(s.text(), raw);
        s.select_all();
        assert!(s.selected_frame().is_none());
    }
    #[test]
    fn copy_during_crop_keeps_enter_bound_to_the_same_frame() {
        let image = format!("![视频帧](attachment:{})", "b".repeat(64));
        let raw = format!("{image}\n{image}");
        let mut s = note(&raw);
        let view = s.projection().cloned().unwrap();
        let first = view.frames[0].offset;
        let second = view.frames[1].offset;
        let crop = Crop([500, 800, 8000, 9000]);
        s.select_word_at_display(first, Some(&view));
        s.area.as_mut().unwrap().crop = Some((first, crop));
        assert_eq!(s.crop_key("c"), None);
        assert_eq!(s.clipboard_text(true), Some(image.as_str()));
        s.select_word_at_display(first, Some(&view));
        assert_eq!(s.crop_key("enter"), Some(true));
        assert_eq!(s.selected_frame().unwrap().picture.crop, crop);
        assert!(s.undo());
        assert_eq!(s.text(), raw);
        assert!(s.redo());
        assert_eq!(s.selected_frame().unwrap().picture.crop, crop);
        assert!(s.undo());

        s.area.as_mut().unwrap().crop = Some((first, crop));
        s.select_word_at_display(second, Some(&view));
        assert!(s.area.as_ref().unwrap().crop.is_none());
        // Identical digests do not make two occurrences interchangeable.
        s.area.as_mut().unwrap().crop = Some((first, crop));
        assert_eq!(s.crop_key("enter"), Some(false));
        s.area.as_mut().unwrap().crop = Some((second, crop));
        assert_eq!(s.crop_key("escape"), Some(false));
        assert_eq!(s.crop_key("enter"), None);
        s.area.as_mut().unwrap().crop = Some((second, crop));
        s.replace_utf8(s.selected_range.clone(), &image);
        assert!(s.area.as_ref().unwrap().crop.is_none());
        assert_eq!(s.text(), raw);
    }
    #[test]
    fn rejected_crop_keeps_enter_from_replacing_a_selected_image() {
        let image = format!("![视频帧](attachment:{})", "b".repeat(64));
        let mut s = note(&image);
        s.select_all();
        let crop = Crop([500, 800, 8000, 9000]);
        let area = s.area.as_mut().unwrap();
        area.limit = image.len();
        area.crop = Some((0, crop));
        for _ in 0..2 {
            assert_eq!(s.crop_key("enter"), Some(false));
            assert!(s.area.as_ref().unwrap().overflow);
            assert_eq!(s.text(), image);
        }
        s.area.as_mut().unwrap().limit = 4096;
        assert_eq!(s.crop_key("enter"), Some(true));
        assert_eq!(s.selected_frame().unwrap().picture.crop, crop);
        assert!(s.undo());
        assert_eq!(s.text(), image);
        assert!(!s.undo());
    }
    #[test]
    fn references_preserve_source_selection_and_history() {
        let hash = "b".repeat(64);
        let link = format!("[00:01](#t=1000&media={hash})");
        let frame = format!("![视频帧](attachment:{hash})");
        let raw = format!("🙂{link}\n{frame}");
        let mut s = note(&raw);
        assert_eq!(s.projection().unwrap().frames.len(), 1);
        assert_eq!(s.display_text(), "🙂00:01\n▧ 视频帧");
        assert_eq!(
            s.timestamp_at(s.display_text().find('▧').unwrap()),
            Some((1000, Some(hash.clone())))
        );
        assert_eq!(s.timestamp_at(8), Some((1000, Some(hash))));
        for pos in [0, 4, 4 + link.len(), 5 + link.len(), raw.len()] {
            let view = s.projection().map(Rc::as_ref);
            assert_eq!(
                s.content_offset_from_display(s.display_offset(pos, view), view),
                pos
            );
        }
        s.move_left(true);
        assert_eq!(&s.text()[s.selected_range.clone()], frame);
        s.backspace();
        assert_eq!(s.display_text(), "🙂00:01\n");
        assert!(s.undo());
        assert_eq!(s.text(), raw);
        let view = s.projection().cloned();
        s.select_word_at_display(6, view.as_deref());
        assert_eq!(&s.text()[s.selected_range.clone()], link);
        s.replace_and_mark_utf16(None, "中", None);
        assert_eq!(s.projection().unwrap().frames.len(), 1);
        assert!(
            note(&format!("文中{frame}"))
                .projection()
                .unwrap()
                .frames
                .is_empty()
        );
        assert_eq!(s.display_text(), "🙂中\n▧ 视频帧");
        s.replace_utf16(None, "中文");
        assert_eq!(s.text(), format!("🙂中文\n{frame}"));
        s.area.as_mut().unwrap().source_mode = true;
        assert_eq!(s.display_text(), s.text());
    }

    #[test]
    fn code_plain_text_and_nested_styles() {
        let raw = "`[01](#t=1)`\n\n```\n- text";
        let mut s = note(raw);
        assert_eq!(s.display_text(), raw);
        s.newline(false);
        assert_eq!(s.text(), format!("{raw}\n"));
        let s = note("# **_强调_**");
        assert!(
            s.markdown_styles()
                .iter()
                .any(|(r, style)| &s.display_text()[r.clone()] == "强调"
                    && style.bold
                    && style.italic
                    && style.heading == 1)
        );
        let mut plain = TextInputState::document("- text".to_owned(), false, 32);
        plain.newline(false);
        assert_eq!(plain.text(), "- text\n");
    }

    #[test]
    fn format_toggle_limits_and_composition() {
        let mut s = note("你好");
        s.select_all();
        s.format_markdown(Format::Bold);
        assert_eq!(s.text(), "**你好**");
        assert_eq!(s.selected_range, 2..8);
        s.format_markdown(Format::Bold);
        assert_eq!(s.text(), "你好");
        s.area.as_mut().unwrap().limit = 6;
        s.format_markdown(Format::Italic);
        assert_eq!(s.selected_range, 0..6);
        assert_eq!(s.text(), "你好");
        s.replace_and_mark_utf16(None, "拼", None);
        s.format_markdown(Format::Heading);
        assert!(s.marked_range.is_some());
        assert_eq!(s.text(), "拼");
    }

    #[test]
    fn slash_and_continuation() {
        let mut s = note("/");
        s.slash_key("down");
        s.slash_key("down");
        s.slash_key("down");
        s.slash_key("enter");
        assert_eq!(s.text(), "- [ ] ");
        assert!(s.undo());
        assert_eq!(s.text(), "/");
        for (line, next) in [
            ("- [x] 写", "- [ ] "),
            ("  9. nine", "  10. "),
            ("> 引用", "> "),
        ] {
            let mut s = note(line);
            s.newline(false);
            assert_eq!(s.text(), format!("{line}\n{next}"));
            s.newline(false);
            assert_eq!(s.text(), format!("{line}\n"));
        }
    }
}
