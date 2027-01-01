//! Reading a note: its title, its outline, and a formatted view.
mod blocks;
mod inline;
mod render;
#[cfg(test)]
mod tests;

use crate::ui::kit::ThemeTokens;
use blocks::Blocks;
use gpui::{AnyElement, App, RenderImage, SharedString, Window};
use inline::{Ahead, Piece, Rich};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;

type Open = Rc<dyn Fn(&str, &mut Window, &mut App)>;
const TITLE_CHARS: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Heading {
    pub level: u8,
    pub text: String,
    pub offset: usize,
}

#[derive(Clone)]
pub(super) enum Picture {
    Loading,
    Missing,
    Ready(Arc<RenderImage>),
}

fn headings(md: &str) -> impl Iterator<Item = Heading> + '_ {
    let src = if blocks::may_have_heading(md) { md } else { "" };
    Blocks::of(blocks::iter_lines(src), Some(md), true).filter_map(|b| match b {
        blocks::Block::Heading(level, text, offset) => {
            let text = inline::plain(&text);
            (!text.is_empty()).then_some(Heading {
                level,
                text,
                offset,
            })
        }
        _ => None,
    })
}

fn for_each_bare<'a>(mut lines: blocks::LineIter<'a>, mut visit: impl FnMut(&'a str) -> bool) {
    let mut in_fence: Option<(u8, usize)> = None;
    for l in lines.by_ref() {
        let unindented = blocks::indent(l.text) < 4;
        if let Some((mark, width)) = in_fence {
            if unindented {
                let t = blocks::trim_fast(l.text);
                if t.len() >= width && t.bytes().all(|b| b == mark) {
                    in_fence = None;
                }
            }
            continue;
        }
        if unindented && let Some(f) = blocks::fence(blocks::trim_fast(l.text)) {
            in_fence = Some(f);
            continue;
        }
        if let Some(b) = blocks::bare(l.text).filter(|b| !b.is_empty())
            && !visit(b)
        {
            break;
        }
    }
}

fn fallback_title(markdown: &str) -> String {
    let (mut found, mut fallback) = (None, None);
    for_each_bare(blocks::iter_lines(markdown), |bare| {
        let (words, plain) = inline::words_and_plain(bare);
        if !words.is_empty() {
            found = Some(clip(&words));
            return false;
        }
        if fallback.is_none() && !plain.is_empty() {
            fallback = Some(plain);
        }
        true
    });
    found.unwrap_or_else(|| fallback.map_or_else(String::new, |s| clip(&s)))
}

pub(super) fn title(md: &str) -> String {
    headings(md)
        .next()
        .map_or_else(|| fallback_title(md), |h| clip(&h.text))
}

pub(super) fn title_and_outline(md: &str) -> (String, Vec<Heading>) {
    let outline = outline(md);
    let title = outline
        .first()
        .map_or_else(|| fallback_title(md), |h| clip(&h.text));
    (title, outline)
}

pub(super) fn excerpt(md: &str, title: &str) -> String {
    excerpt_from(blocks::iter_lines(md), title, false)
}

pub(super) fn title_and_excerpt(md: &str) -> (String, String) {
    let mut lines = blocks::iter_lines(md);
    if let Some(l) = lines.by_ref().find(|l| !blocks::is_blank(l.text))
        && blocks::indent(l.text) < 4
        && let Some((_, raw)) = blocks::heading(blocks::trim_fast(l.text))
    {
        let head = inline::plain_cow(raw);
        if !head.is_empty() {
            let t = clip(&head);
            let ex = excerpt_from(lines, &t, false);
            return (t, ex);
        }
    }
    let t = title(md);
    let ex = excerpt(md, &t);
    (t, ex)
}

fn excerpt_from(lines: blocks::LineIter<'_>, title: &str, mut named: bool) -> String {
    let (mut text, mut chars) = (String::new(), 0usize);
    for_each_bare(lines, |bare| {
        let line = inline::plain_cow(bare);
        if line.is_empty() {
            return true;
        }
        if !named && clip_str(&line) == title {
            named = true;
            return true;
        }
        if !text.is_empty() {
            text.push(' ');
            chars += 1;
        }
        text.push_str(&line);
        chars += if line.is_ascii() {
            line.len()
        } else {
            line.chars().count()
        };
        chars <= TITLE_CHARS
    });
    text.truncate(clip_str(&text).len());
    text
}

fn clip_str(full: &str) -> &str {
    if full.len() <= TITLE_CHARS {
        return full.trim_end();
    }
    if full.is_ascii() {
        return full[..TITLE_CHARS].trim_end();
    }
    let Some((idx, next)) = full.char_indices().nth(TITLE_CHARS) else {
        return full.trim_end();
    };
    let prev = full[..idx].chars().next_back().unwrap_or(' ');
    let plain = |c| {
        matches!(
            c,
            ' '..='~' | '\u{3000}'..='\u{301F}' | '\u{4E00}'..='\u{9FFF}' | '\u{FF01}'..='\u{FF5E}'
        )
    };
    if plain(prev) && plain(next) {
        return full[..idx].trim_end();
    }
    let (mut end, mut chars) = (0, 0);
    for g in full.graphemes(true) {
        chars += g.chars().count();
        if chars > TITLE_CHARS {
            break;
        }
        end += g.len();
    }
    full[..end].trim_end()
}

fn clip(full: &str) -> String {
    clip_str(full).to_owned()
}

pub(super) fn outline(markdown: &str) -> Vec<Heading> {
    headings(markdown).collect()
}

#[inline]
fn non_ws_chars(s: &str) -> usize {
    let (bytes, mut shown, mut i) = (s.as_bytes(), 0usize, 0);
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            shown += usize::from(!matches!(b, b' ' | b'\t'..=b'\r'));
            i += 1;
        } else if matches!(b, 0xC2 | 0xE1 | 0xE2 | 0xE3) {
            let ch = s[i..].chars().next().unwrap_or(' ');
            shown += usize::from(!ch.is_whitespace());
            i += ch.len_utf8();
        } else {
            shown += usize::from((b as i8) >= -64);
            i += 1;
        }
    }
    shown
}

/// Non-whitespace characters excluding concealed link targets (O(N), zero alloc).
pub(super) fn count(markdown: &str, own: fn(&str) -> bool) -> usize {
    let shown = non_ws_chars(markdown);
    if !markdown.contains("](") && !markdown.contains("]]") {
        return shown;
    }
    let mut hidden = 0usize;
    let mut hide = |t: &str| {
        if own(t) {
            hidden += non_ws_chars(t) + 2
        }
    };
    for line in blocks::iter_lines(markdown)
        .map(|l| l.text)
        .filter(|l| l.contains("](") || l.contains("]]"))
    {
        let (mut dbl, mut mid, mut par, mut at) = (
            Ahead::new(line, "]]"),
            Ahead::new(line, "]("),
            Ahead::new(line, ")"),
            0,
        );
        while let Some(rel) = line[at..].find('[') {
            let open = at + rel;
            at = open + 1;
            if line[open..].starts_with("[[") {
                let end = dbl.from(open + 2);
                if end < line.len() && end > open + 2 {
                    hide(&line[open + 2..end]);
                    at = end + 2;
                } else if end == line.len() && mid.from(at) == line.len() {
                    break;
                }
            } else {
                let m = mid.from(at);
                let end = if m < line.len() {
                    par.from(m + 2)
                } else {
                    line.len()
                };
                if end == line.len() {
                    let Some(w) = (dbl.from(at) < line.len())
                        .then(|| line[at..].find("[["))
                        .flatten()
                    else {
                        break;
                    };
                    at += w;
                } else if !line.as_bytes()[at..m].contains(&b'[') && end > m + 2 {
                    hide(&line[m + 2..end]);
                    at = end + 1;
                }
            }
        }
    }
    shown.saturating_sub(hidden)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Block {
    Heading(u8, Rich),
    Text(Rich),
    Code(SharedString),
    Quote(Vec<Block>),
    List(Option<u32>, Vec<(Option<bool>, Vec<Block>)>),
    Table(Vec<Vec<Rich>>),
    Rule,
    Picture(Option<String>, SharedString),
}

fn read<'a>(
    blocks: Blocks<'a, impl Iterator<Item = blocks::Line<'a>>>,
    depth: usize,
) -> Vec<Block> {
    let mut found = Vec::new();
    let push_text = |out: &mut Vec<Block>, s: &str| {
        out.extend(inline::pieces(s).into_iter().map(|p| match p {
            Piece::Text(t) => Block::Text(t),
            Piece::Picture(d, c) => Block::Picture(d, c),
        }));
    };
    let sub = |lines: &[blocks::Line<'_>]| {
        if depth < blocks::DEPTH {
            return read(Blocks::of(lines.iter().copied(), None, false), depth + 1);
        }
        let mut out = Vec::new();
        lines.iter().for_each(|l| push_text(&mut out, l.text));
        out
    };
    for block in blocks {
        match block {
            blocks::Block::Heading(level, text, _) => {
                let r = inline::rich(&text);
                found.extend((!r.text.is_empty()).then_some(Block::Heading(level, r)));
            }
            blocks::Block::Text(s) => push_text(&mut found, &s),
            blocks::Block::Code(t) => found.push(Block::Code(t.into())),
            blocks::Block::Quote(lines) => found.push(Block::Quote(sub(&lines))),
            blocks::Block::List(start, items) => found.push(Block::List(
                start,
                items.into_iter().map(|(t, l)| (t, sub(&l))).collect(),
            )),
            blocks::Block::Table(cols, rows) => found.push(Block::Table(
                rows.into_iter()
                    .map(|row| {
                        let mut cells = Vec::with_capacity(cols.min(8));
                        blocks::visit_cells(row, |c| {
                            cells.push(inline::rich(&c));
                            cells.len() < cols
                        });
                        cells
                    })
                    .collect(),
            )),
            blocks::Block::Rule => found.push(Block::Rule),
        }
    }
    found
}

fn collect(blocks: &[Block], seen: &mut HashSet<String>, found: &mut Vec<String>) {
    for block in blocks {
        match block {
            Block::Picture(Some(d), _) if seen.insert(d.clone()) => found.push(d.clone()),
            Block::Quote(inner) => collect(inner, seen, found),
            Block::List(_, items) => items.iter().for_each(|(_, b)| collect(b, seen, found)),
            _ => {}
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Page {
    blocks: Vec<Block>,
}

impl Page {
    pub fn parse(md: &str) -> Self {
        Self {
            blocks: read(Blocks::of(blocks::iter_lines(md), Some(md), false), 0),
        }
    }

    pub fn pictures(&self) -> Vec<String> {
        let mut found = Vec::new();
        collect(&self.blocks, &mut HashSet::new(), &mut found);
        found
    }

    pub fn render(
        &self,
        pictures: &HashMap<String, Picture>,
        t: ThemeTokens,
        english: bool,
        open: Open,
    ) -> AnyElement {
        render::page(&self.blocks, pictures, t, english, open)
    }
}
