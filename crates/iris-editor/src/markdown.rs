//! Just enough Markdown to color a line, fold a section and carry on a list.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineKind {
    Text,
    Heading(u8),
    Fence,
    Code,
}

impl LineKind {
    pub fn is_code(self) -> bool {
        matches!(self, Self::Fence | Self::Code)
    }
}

/// Text the reader can click. `target` is handed back to the host untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub range: Range<usize>,
    pub target: String,
}

pub(crate) fn line_kinds(text: &str) -> Vec<LineKind> {
    let mut fence: Option<(u8, usize)> = None;
    text.split('\n')
        .map(|line| {
            let body = line.trim_start();
            let mark = body.bytes().next().filter(|b| matches!(b, b'`' | b'~'));
            let run = mark.map_or(0, |m| body.bytes().take_while(|b| *b == m).count());
            match (fence, mark) {
                (Some((open, len)), Some(m))
                    if m == open && run >= len && body[run..].trim().is_empty() =>
                {
                    fence = None;
                    LineKind::Fence
                }
                (Some(_), _) => LineKind::Code,
                (None, Some(m)) if run >= 3 => {
                    fence = Some((m, run));
                    LineKind::Fence
                }
                _ => {
                    let level = line.bytes().take_while(|b| *b == b'#').count();
                    if (1..=6).contains(&level) && line[level..].starts_with(' ') {
                        LineKind::Heading(level as u8)
                    } else {
                        LineKind::Text
                    }
                }
            }
        })
        .collect()
}

/// What a line starts with, and what the line after it should start with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Prefix {
    pub len: usize,
    pub next: String,
    pub is_item: bool,
}

impl Prefix {
    pub fn indent(line: &str) -> Self {
        let len = line.len() - line.trim_start_matches([' ', '\t']).len();
        Self {
            len,
            next: line[..len].to_owned(),
            is_item: false,
        }
    }

    pub fn of(line: &str) -> Self {
        let indent = Self::indent(line);
        let body = &line[indent.len..];
        let digits = body.bytes().take_while(u8::is_ascii_digit).count();
        let (mark, next) = if body.starts_with("> ") {
            (2, "> ".to_owned())
        } else if ["- ", "* ", "+ "].iter().any(|m| body.starts_with(m)) {
            (2, body[..2].to_owned())
        } else if (1..=9).contains(&digits)
            && [". ", ") "].iter().any(|m| body[digits..].starts_with(m))
        {
            let number: u32 = body[..digits].parse().unwrap_or(0);
            let end = &body[digits..digits + 2];
            (digits + 2, format!("{}{end}", number + 1))
        } else {
            return indent;
        };
        let rest = &body[mark..];
        let task = ["[ ] ", "[x] ", "[X] "].iter().any(|t| rest.starts_with(t));
        Self {
            len: indent.len + mark + if task { 4 } else { 0 },
            next: format!("{}{next}{}", indent.next, if task { "[ ] " } else { "" }),
            is_item: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Tone {
    #[default]
    Text,
    Dim,
    Code,
    Link,
    /// Takes up room but is not seen.
    Clear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Class {
    pub tone: Tone,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
}

/// Links written in Markdown itself: `[[note]]`, `[text](target)` and images.
pub fn links(line: &str) -> Vec<Link> {
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(open) = line[at..].find('[').map(|i| at + i) {
        at = open + 1;
        let rest = &line[open..];
        if let Some(body) = rest.strip_prefix("[[") {
            if let Some(end) = body.find("]]").filter(|end| *end > 0) {
                found.push(Link {
                    range: open..open + end + 4,
                    target: body[..end].to_owned(),
                });
                at = open + end + 4;
            }
        } else if let Some(middle) = rest.find("](")
            && let Some(end) = rest[middle..].find(')').map(|i| middle + i)
            && end > middle + 2
            && !rest[1..middle].contains('[')
        {
            found.push(Link {
                range: open..open + end + 1,
                target: rest[middle + 2..end].to_owned(),
            });
            at = open + end + 1;
        }
    }
    found
}

/// A link that reads as its label and moves as one character. Its brackets
/// become the padding of a small tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Atom {
    pub range: Range<usize>,
    /// The part that is not drawn.
    pub hidden: Range<usize>,
    pub target: String,
    pub is_picture: bool,
}

impl Atom {
    /// The label and its brackets.
    pub fn tag(&self) -> Range<usize> {
        self.range.start..self.hidden.start
    }
}

/// Links of a line whose target only means something to the host.
pub(crate) fn atoms(line: &str, conceal: &dyn Fn(&str) -> bool) -> Vec<Atom> {
    links(line)
        .into_iter()
        .filter(|link| !line[link.range.clone()].starts_with("[[") && conceal(&link.target))
        .map(|link| {
            let is_picture = line[..link.range.start].ends_with('!');
            let start = link.range.start - usize::from(is_picture);
            // The target follows "](" and is followed by ")".
            let hidden = link.range.end - link.target.len() - 2..link.range.end;
            Atom {
                range: start..link.range.end,
                hidden,
                target: link.target,
                is_picture,
            }
        })
        .collect()
}

/// Color runs that cover the whole line. `tags` are drawn without brackets.
pub(crate) fn runs(
    line: &str,
    kind: LineKind,
    links: &[Link],
    tags: &[Range<usize>],
) -> Vec<(usize, Class)> {
    let mut classes = vec![Class::default(); line.len()];
    match kind {
        LineKind::Fence => paint(&mut classes, 0..line.len(), |c| c.tone = Tone::Dim),
        LineKind::Code => paint(&mut classes, 0..line.len(), |c| c.tone = Tone::Code),
        LineKind::Heading(level) => {
            paint(&mut classes, 0..line.len(), |c| c.bold = true);
            paint(&mut classes, 0..level as usize, |c| {
                *c = Class {
                    tone: Tone::Dim,
                    ..Class::default()
                }
            });
            inline(line, &mut classes);
        }
        LineKind::Text => {
            let prefix = Prefix::of(line);
            if prefix.is_item {
                paint(&mut classes, 0..prefix.len, |c| c.tone = Tone::Dim);
            }
            inline(line, &mut classes);
        }
    }
    if !kind.is_code() {
        for link in links {
            paint(&mut classes, link.range.clone(), |c| c.tone = Tone::Link);
        }
        for tag in tags {
            for side in [tag.start..tag.start + 1, tag.end - 1..tag.end] {
                paint(&mut classes, side, |c| c.tone = Tone::Clear);
            }
        }
    }
    let mut runs: Vec<(usize, Class)> = Vec::new();
    for class in classes {
        match runs.last_mut() {
            Some((len, last)) if *last == class => *len += 1,
            _ => runs.push((1, class)),
        }
    }
    runs
}

fn paint(classes: &mut [Class], range: Range<usize>, with: impl Fn(&mut Class)) {
    classes[range].iter_mut().for_each(with);
}

fn inline(line: &str, classes: &mut [Class]) {
    let bytes = line.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' {
            at += 2;
            continue;
        }
        let rest = &line.as_bytes()[at..];
        let Some(mark) = ["`", "**", "~~", "*"]
            .into_iter()
            .find(|m| rest.starts_with(m.as_bytes()))
        else {
            at += 1;
            continue;
        };
        let open = at + mark.len();
        // Marks are ASCII, so `open` is always a character boundary.
        let close = line[open..].find(mark).map(|i| open + i);
        let Some(close) = close.filter(|close| {
            let inner = &line[open..*close];
            !inner.is_empty()
                && (mark == "`"
                    || !(inner.starts_with(char::is_whitespace)
                        || inner.ends_with(char::is_whitespace)))
        }) else {
            at = open;
            continue;
        };
        let end = close + mark.len();
        paint(classes, open..close, |c| match mark {
            "`" => c.tone = Tone::Code,
            "**" => c.bold = true,
            "~~" => c.strike = true,
            _ => c.italic = true,
        });
        for side in [at..open, close..end] {
            paint(classes, side, |c| c.tone = Tone::Dim);
        }
        if mark == "`" {
            at = end;
        } else {
            // Look for more marks inside, for example code in bold text.
            inline(&line[open..close], &mut classes[open..close]);
            at = end;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fences_hide_headings_until_they_close() {
        use LineKind::*;
        assert_eq!(
            line_kinds("# a\n```rust\n# b\n~~~\n```\n## c\n#d"),
            [Heading(1), Fence, Code, Code, Fence, Heading(2), Text]
        );
    }

    #[test]
    fn a_prefix_knows_the_next_item() {
        for (line, len, next, is_item) in [
            ("- 山", 2, "- ", true),
            ("  9. x", 5, "  10. ", true),
            ("- [x] 完成", 6, "- [ ] ", true),
            ("> 引用", 2, "> ", true),
            ("  text", 2, "  ", false),
            ("2026. ", 6, "2027. ", true),
            ("-x", 0, "", false),
        ] {
            let found = Prefix::of(line);
            assert_eq!(
                (found.len, found.next.as_str(), found.is_item),
                (len, next, is_item),
                "{line}"
            );
        }
    }

    #[test]
    fn links_keep_their_target() {
        let line = "见 [[光线笔记]] 和 ![最亮](frames/1.png)，[空]() [x]";
        let found: Vec<_> = links(line)
            .into_iter()
            .map(|l| (line[l.range].to_owned(), l.target))
            .collect();
        assert_eq!(
            found,
            [
                ("[[光线笔记]]".to_owned(), "光线笔记".to_owned()),
                ("[最亮](frames/1.png)".to_owned(), "frames/1.png".to_owned()),
            ]
        );
    }

    #[test]
    fn atoms_hide_only_what_the_host_owns() {
        let line = "山[00:12](#t=1) ![帧](attachment:a) [网](https://b) [[#t]]";
        let found: Vec<_> = atoms(line, &|target| !target.starts_with("https"))
            .into_iter()
            .map(|a| (&line[a.range], &line[a.hidden], a.is_picture))
            .collect();
        assert_eq!(
            found,
            [
                ("[00:12](#t=1)", "(#t=1)", false),
                ("![帧](attachment:a)", "(attachment:a)", true),
            ]
        );
    }

    #[test]
    fn a_tag_keeps_the_room_of_its_brackets() {
        let line = "山[00:12](#t=1) 后";
        let tags: Vec<_> = atoms(line, &|_| true).iter().map(Atom::tag).collect();
        assert_eq!(&line[tags[0].clone()], "[00:12]");
        let tones: Vec<_> = runs(line, LineKind::Text, &links(line), &tags)
            .into_iter()
            .map(|(len, class)| (len, class.tone))
            .collect();
        assert_eq!(
            tones,
            [
                (3, Tone::Text),
                (1, Tone::Clear),
                (5, Tone::Link),
                (1, Tone::Clear),
                (6, Tone::Link),
                (4, Tone::Text),
            ]
        );
    }

    #[test]
    fn runs_cover_every_line_and_end_on_characters() {
        for line in [
            "",
            "普通**粗体 `代码`**和*斜体*",
            "# 标题 ~~删除~~",
            "\\*山* ** 不成对 `",
            "- [ ] **",
            "***山***",
            "\\山",
        ] {
            for kind in [line_kinds(line)[0], LineKind::Text, LineKind::Code] {
                let mut at = 0;
                for (len, _) in runs(line, kind, &links(line), &[]) {
                    at += len;
                    assert!(line.is_char_boundary(at), "{line} at {at}");
                }
                assert_eq!(at, line.len());
            }
        }
    }
}
