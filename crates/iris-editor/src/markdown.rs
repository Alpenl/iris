//! Just enough Markdown to color a line, fold a section and carry on a list.
use std::ops::Range;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum LineKind {
    Text,
    Heading(u8),
    Fence,
    Code,
    Indented,
}

impl LineKind {
    pub fn is_code(self) -> bool {
        matches!(self, Self::Fence | Self::Code | Self::Indented)
    }
}

/// Text the reader can click. `target` is handed back to the host untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub range: Range<usize>,
    pub target: String,
}

pub(crate) fn is_fence_like(line: &str) -> bool {
    let b = line.trim_start().as_bytes();
    b.starts_with(b"```") || b.starts_with(b"~~~")
}

fn indented(line: &str) -> bool {
    line.starts_with("    ") || line.starts_with('\t')
}
pub(crate) fn line_kinds(text: &str) -> Vec<LineKind> {
    let mut fence = None;
    text.split('\n')
        .map(|l| classify_line(l, &mut fence))
        .collect()
}
/// Links written in Markdown itself: `[[note]]`, `[text](target)` and images.
pub fn links(line: &str) -> Vec<Link> {
    let mut found = Vec::new();
    scan_links(line, |range, t, _| {
        let target = t.to_owned();
        found.push(Link { range, target });
    });
    found
}
fn tone(tone: Tone) -> Class {
    Class {
        tone,
        ..Class::default()
    }
}

pub(crate) fn classify_line(line: &str, fence: &mut Option<(u8, usize)>) -> LineKind {
    if fence.is_none() && indented(line) {
        return LineKind::Indented;
    }
    let bytes = line.as_bytes();
    let plain = |&b: &u8| (0x21..0x80).contains(&b) && !matches!(b, b'`' | b'~' | b'#');
    if fence.is_none() && bytes.first().is_some_and(plain) {
        return LineKind::Text;
    }
    let body = line.trim_start();
    let mark = body.bytes().next().filter(|b| matches!(b, b'`' | b'~'));
    let run = mark.map_or(0, |m| body.bytes().take_while(|&b| b == m).count());
    match (*fence, mark) {
        (Some((o, n)), Some(m)) if m == o && run >= n && body[run..].trim().is_empty() => {
            *fence = None;
            LineKind::Fence
        }
        (Some(_), _) => LineKind::Code,
        (None, Some(m)) if run >= 3 => {
            *fence = Some((m, run));
            LineKind::Fence
        }
        _ => {
            let lvl = bytes.iter().take_while(|&&b| b == b'#').count();
            if (1..=6).contains(&lvl) && bytes.get(lvl) == Some(&b' ') {
                LineKind::Heading(lvl as u8)
            } else {
                LineKind::Text
            }
        }
    }
}

/// What a line starts with, and what the line after it should start with.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Prefix {
    pub len: usize,
    pub next: String,
    pub is_item: bool,
}

impl Prefix {
    fn parse(line: &str) -> Option<(usize, usize, bool, usize)> {
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        let body = &line[indent..];
        let (mark, ordered) = if matches!(body.get(..2), Some("> " | "- " | "* " | "+ ")) {
            (2, false)
        } else {
            let d = body.bytes().take_while(u8::is_ascii_digit).count();
            let sep = (1..=9).contains(&d) && matches!(body.get(d..d + 2), Some(". " | ") "));
            sep.then_some((d + 2, true))?
        };
        let task = matches!(body.get(mark..mark + 4), Some("[ ] " | "[x] " | "[X] "));
        Some((indent, mark, ordered, usize::from(task) * 4))
    }

    pub fn item_len(line: &str) -> Option<usize> {
        Self::parse(line).map(|(i, m, _, t)| i + m + t)
    }

    pub fn of(line: &str, code: bool) -> Self {
        let Some((indent, mark, ordered, task)) = (!code).then(|| Self::parse(line)).flatten()
        else {
            let len = line.len() - line.trim_start_matches([' ', '\t']).len();
            return Self {
                len,
                next: line[..len].to_owned(),
                is_item: false,
            };
        };
        let body = &line[indent..];
        let next = if ordered {
            let n = body[..mark - 2].parse::<u32>().unwrap_or(0) + 1;
            format!("{n}{}", &body[mark - 2..mark])
        } else {
            body[..mark].to_owned()
        };
        let check = if task > 0 { "[ ] " } else { "" };
        Self {
            len: indent + mark + task,
            next: format!("{}{next}{check}", &line[..indent]),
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
    Clear,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Class {
    pub tone: Tone,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
}

/// Parse the source immediately after `](`. Return the target without an
/// optional title and the byte count through the closing parenthesis.
pub fn link_destination(source: &str) -> Option<(&str, usize)> {
    const MAX_LINK_DEST: usize = 2048;
    let slice = &source[..source.floor_char_boundary(MAX_LINK_DEST)];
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
            b')' if depth == 0 => return (i > url_start).then_some((&slice[url_start..i], i + 1)),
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
    (!url.is_empty() && depth == 0 && bytes.get(i) == Some(&b')')).then_some((url, i + 1))
}

/// Scans every Markdown link in `line` in strictly O(L) time.
fn scan_links<'a>(line: &'a str, mut emit: impl FnMut(Range<usize>, &'a str, Option<usize>)) {
    if indented(line) {
        return;
    }
    let bytes = line.as_bytes();
    let mut code = 0;
    let (mut at, mut wiki, mut mid) = (0, Some(0), Some(0));
    let next = |slot: &mut Option<usize>, from: usize, pat: &str| {
        if (*slot)? < from {
            *slot = line[from..].find(pat).map(|i| from + i);
        }
        *slot
    };
    while at < bytes.len() && (wiki.is_some() || mid.is_some()) {
        // Match the reference indexer's literal spans. A quoted link must not
        // activate a host command or conceal any part of its source text.
        if bytes[at] == b'`' {
            let width = bytes[at..].iter().take_while(|&&b| b == b'`').count();
            if code == 0 {
                code = width;
            } else if code == width {
                code = 0;
            }
            at += width;
            continue;
        }
        if code == 0 && bytes[at] == b'\\' {
            at += if bytes[at..].starts_with(b"\\![") {
                3
            } else {
                2
            };
            continue;
        }
        let open = at;
        at += 1;
        if code != 0 || bytes[open] != b'[' {
            continue;
        }
        if line[open..].starts_with("[[") {
            if let Some(end) = next(&mut wiki, open + 2, "]]")
                && end > open + 2
            {
                emit(open..end + 2, &line[open + 2..end], None);
                at = end + 2;
            }
        } else if let Some(m) = next(&mut mid, open + 1, "](")
            && !line[open + 1..m].contains('[')
            && let Some((target, consumed)) = link_destination(&line[m + 2..])
        {
            at = m + 2 + consumed;
            emit(open..at, target, Some(m + 1));
        }
    }
}

/// A link that reads as its label and moves as one character.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Atom {
    pub range: Range<usize>,
    pub hidden: Range<usize>,
    pub target: String,
    pub is_picture: bool,
}

pub(crate) fn scan_concealed<'a>(
    line: &'a str,
    conceal: &dyn Fn(&str) -> bool,
    mut emit: impl FnMut(Range<usize>, Range<usize>, &'a str),
) {
    if line.contains("](") {
        scan_links(line, |r, t, hidden| {
            if let Some(start) = hidden
                && conceal(t)
            {
                emit(r.clone(), start..r.end, t);
            }
        });
    }
}

pub(crate) fn atoms(line: &str, conceal: &dyn Fn(&str) -> bool) -> Vec<Atom> {
    let mut found = Vec::new();
    scan_concealed(line, conceal, |r, hidden, t| {
        let is_picture = line[..r.start].ends_with('!');
        let range = r.start - usize::from(is_picture)..r.end;
        found.push(Atom {
            range,
            hidden,
            target: t.to_owned(),
            is_picture,
        });
    });
    found
}

/// Color runs that cover the whole line. `tags` are drawn without brackets.
pub(crate) fn runs(
    line: &str,
    kind: LineKind,
    links: &[Link],
    tags: &[Range<usize>],
) -> Vec<(usize, Class)> {
    if line.is_empty() {
        return Vec::new();
    }
    let has_marks = line.bytes().any(|b| matches!(b, b'`' | b'*' | b'~'));
    match kind {
        LineKind::Fence => return vec![(line.len(), tone(Tone::Dim))],
        LineKind::Code | LineKind::Indented => return vec![(line.len(), tone(Tone::Code))],
        LineKind::Text
            if !has_marks
                && links.is_empty()
                && tags.is_empty()
                && Prefix::item_len(line).is_none() =>
        {
            return vec![(line.len(), Class::default())];
        }
        _ => {}
    }

    let (mut stack, mut heap) = ([Class::default(); 512], Vec::new());
    let cls: &mut [Class] = if line.len() <= stack.len() {
        &mut stack[..line.len()]
    } else {
        heap.resize(line.len(), Class::default());
        &mut heap
    };
    if let LineKind::Heading(lvl) = kind {
        cls.fill(Class {
            bold: true,
            ..Class::default()
        });
        cls[..lvl as usize].fill(tone(Tone::Dim));
    } else if let Some(len) = Prefix::item_len(line) {
        cls[..len].fill(tone(Tone::Dim));
    }
    if has_marks {
        inline(line, cls);
    }
    for l in links {
        cls[l.range.clone()]
            .iter_mut()
            .for_each(|c| c.tone = Tone::Link);
    }
    for t in tags.iter().filter(|t| t.len() >= 2) {
        cls[t.start].tone = Tone::Clear;
        cls[t.end - 1].tone = Tone::Clear;
    }
    let (mut out, mut i) = (Vec::with_capacity(16), 0);
    while i < cls.len() {
        let (c, start) = (cls[i], i);
        i += 1 + cls[i + 1..].iter().take_while(|&&x| x == c).count();
        out.push((i - start, c));
    }
    out
}

fn inline(line: &str, cls: &mut [Class]) {
    let (bytes, mut at, mut missing) = (line.as_bytes(), 0, 0u8);
    while let Some(off) = bytes[at..]
        .iter()
        .position(|&b| matches!(b, b'\\' | b'`' | b'*' | b'~'))
    {
        at += off;
        if bytes[at] == b'\\' {
            at += 2;
            if at >= bytes.len() {
                break;
            }
            continue;
        }
        let rest = &bytes[at..];
        let (idx, mark) = match rest[0] {
            b'`' => (0u8, "`"),
            b'*' if rest.starts_with(b"**") => (1u8, "**"),
            b'*' => (3u8, "*"),
            b'~' if rest.starts_with(b"~~") => (2u8, "~~"),
            _ => {
                at += 1;
                continue;
            }
        };
        let open = at + mark.len();
        let close = (missing & (1 << idx) == 0)
            .then(|| line[open..].find(mark).map(|i| open + i))
            .flatten();
        let Some(close) = close else {
            missing |= 1 << idx;
            at = open;
            continue;
        };
        let inner = &line[open..close];
        let ws = inner.starts_with(char::is_whitespace) || inner.ends_with(char::is_whitespace);
        if inner.is_empty() || (mark != "`" && ws) {
            at = open;
            continue;
        }
        let end = close + mark.len();
        for c in &mut cls[open..close] {
            match mark {
                "`" => c.tone = Tone::Code,
                "**" => c.bold = true,
                "~~" => c.strike = true,
                _ => c.italic = true,
            }
        }
        for r in [at..open, close..end] {
            cls[r].iter_mut().for_each(|c| c.tone = Tone::Dim);
        }
        if mark != "`" {
            inline(inner, &mut cls[open..close]);
        }
        at = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fences_and_prefixes() {
        use LineKind::*;
        let k = line_kinds("# a\n```rust\n# b\n~~~\n```\n## c\n#d");
        assert_eq!(k, [Heading(1), Fence, Code, Code, Fence, Heading(2), Text]);
        assert_eq!(line_kinds("\x0c```\n# inside\n\r```"), [Fence, Code, Fence]);
        let cases = [
            ("- 山", 2, "- ", true),
            ("  9. x", 5, "  10. ", true),
            ("- [x] 完成", 6, "- [ ] ", true),
            ("> 引用", 2, "> ", true),
            ("  text", 2, "  ", false),
            ("2026. ", 6, "2027. ", true),
            ("-x", 0, "", false),
        ];
        for (line, len, next, item) in cases {
            let p = Prefix::of(line, false);
            assert_eq!((p.len, p.next.as_str(), p.is_item), (len, next, item));
            assert_eq!(Prefix::item_len(line), item.then_some(len));
        }
    }

    #[test]
    fn literal_links_in_minutes_code_and_escaped_text_stay_visible_and_inert() {
        for line in [
            "    [[会议]] [跳](#t=12) ![图](attachment:1) [去](https://example.invalid)",
            "\t[切换](#t=13)",
            "`[[会议]] [跳](#t=14)`",
            "``[一](#t=1) ` [二](#t=2)``",
            r"\[一](#t=1) \[[记录]] \[网](https://example.invalid) \![图](attachment:a)",
        ] {
            assert!(links(line).is_empty(), "{line}");
            assert!(atoms(line, &|_| true).is_empty(), "{line}");
        }
        let s = r"\山 [前](#t=1) `[忽略](#t=2)` \[[记录]] \\[后](#t=3) [[真实]]";
        let targets: Vec<_> = links(s).into_iter().map(|l| l.target).collect();
        assert_eq!(targets, ["#t=1", "#t=3", "真实"]);
        assert_eq!(atoms(s, &|_| true).len(), 2);
        let kinds = line_kinds("    ```\n    [[未授权]]\n[跳](#t=1)");
        assert!(kinds[0].is_code() && kinds[1].is_code() && !kinds[2].is_code());
    }

    #[test]
    fn titled_destinations_keep_the_original_markup_ranges() {
        let s = r#"[一](#t=0009 "原文") [二](  #t=0) ![图](attachment:ab "右侧") [网](https://x/a(b) "题")"#;
        let destinations: Vec<_> = links(s).into_iter().map(|l| l.target).collect();
        assert_eq!(
            destinations,
            ["#t=0009", "#t=0", "attachment:ab", "https://x/a(b)"]
        );
        let concealed: Vec<_> = atoms(s, &|t| !t.starts_with("https"))
            .into_iter()
            .map(|a| (&s[a.range], &s[a.hidden], a.target))
            .collect();
        assert_eq!(
            concealed,
            [
                (
                    r#"[一](#t=0009 "原文")"#,
                    r#"(#t=0009 "原文")"#,
                    "#t=0009".into()
                ),
                ("[二](  #t=0)", "(  #t=0)", "#t=0".into()),
                (
                    r#"![图](attachment:ab "右侧")"#,
                    r#"(attachment:ab "右侧")"#,
                    "attachment:ab".into()
                ),
            ]
        );
        assert!(links(&format!("[过长]({})", "中".repeat(700))).is_empty());
        assert!(links("[错误](#t=1 漏掉引号)").is_empty());
    }

    #[test]
    fn links_atoms_tags_and_runs() {
        let lk = |range, t: &str| Link {
            range,
            target: t.into(),
        };
        let s = "见 [[光线笔记]] 和 ![最亮](frames/1.png)，[空]() [x]";
        let got: Vec<_> = links(s)
            .into_iter()
            .map(|l| (&s[l.range], l.target))
            .collect();
        assert_eq!(
            got,
            [
                ("[[光线笔记]]", "光线笔记".into()),
                ("[最亮](frames/1.png)", "frames/1.png".into())
            ]
        );
        assert_eq!(links("[a](b [[c]]"), [lk(6..11, "c")]);
        assert_eq!(links("[[]][[ok]]"), [lk(4..10, "ok")]);
        assert_eq!(links("[[a](b)"), [lk(1..7, "b")]);

        let s = "山[00:12](#t=1) ![帧](attachment:a) [网](https://b) [[#t]]";
        let got: Vec<_> = atoms(s, &|t| !t.starts_with("https"))
            .into_iter()
            .map(|a| (&s[a.range], &s[a.hidden], a.is_picture))
            .collect();
        assert_eq!(
            got,
            [
                ("[00:12](#t=1)", "(#t=1)", false),
                ("![帧](attachment:a)", "(attachment:a)", true)
            ]
        );

        let s = "山[00:12](#t=1) 后";
        let tags: Vec<_> = atoms(s, &|_| true)
            .iter()
            .map(|a| a.range.start..a.hidden.start)
            .collect();
        assert_eq!(&s[tags[0].clone()], "[00:12]");
        let got: Vec<_> = runs(s, LineKind::Text, &links(s), &tags)
            .into_iter()
            .map(|(n, c)| (n, c.tone))
            .collect();
        use Tone::{Clear as C, Link as L, Text as T};
        assert_eq!(got, [(3, T), (1, C), (5, L), (1, C), (6, L), (4, T)]);

        let cases = "\n普通**粗体 `代码`**和*斜体*\n# 标题 ~~删除~~\n\\*山* ** 不成对 `\n- [ ] **\n***山***\n\\山\n# plain\n- item\nplain";
        for s in cases.split('\n') {
            for k in [line_kinds(s)[0], LineKind::Text, LineKind::Code] {
                let mut at = 0;
                for (n, _) in runs(s, k, &links(s), &[]) {
                    at += n;
                    assert!(s.is_char_boundary(at), "{s}");
                }
                assert_eq!(at, s.len());
            }
        }
    }
}
