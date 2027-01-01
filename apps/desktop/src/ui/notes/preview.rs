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

fn headings(markdown: &str) -> impl Iterator<Item = Heading> + '_ {
    Blocks::of(blocks::iter_lines(markdown), Some(markdown), true).filter_map(|block| {
        let blocks::Block::Heading(level, text, offset) = block else {
            return None;
        };
        let text = inline::plain(&text);
        (!text.is_empty()).then_some(Heading {
            level,
            text,
            offset,
        })
    })
}

fn bare_lines(markdown: &str) -> impl Iterator<Item = &str> {
    blocks::iter_lines(markdown).filter_map(|l| blocks::bare(l.text).filter(|b| !b.is_empty()))
}

fn fallback_title(markdown: &str) -> String {
    let mut fallback = None;
    for bare in bare_lines(markdown) {
        let (words, plain) = inline::words_and_plain(bare);
        if !words.is_empty() {
            return clip(&words);
        }
        if fallback.is_none() && !plain.is_empty() {
            fallback = Some(plain);
        }
    }
    clip(&fallback.unwrap_or_default())
}

pub(super) fn title(markdown: &str) -> String {
    headings(markdown)
        .next()
        .map_or_else(|| fallback_title(markdown), |h| clip(&h.text))
}

pub(super) fn title_and_outline(markdown: &str) -> (String, Vec<Heading>) {
    let outline = outline(markdown);
    let title = outline
        .first()
        .map_or_else(|| fallback_title(markdown), |h| clip(&h.text));
    (title, outline)
}

pub(super) fn excerpt(markdown: &str, title: &str) -> String {
    let (mut text, mut chars, mut named) = (String::new(), 0usize, false);
    for bare in bare_lines(markdown) {
        let line = inline::plain(bare);
        if line.is_empty()
            || (!named && clip(&line) == title && {
                named = true;
                true
            })
        {
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
            chars += 1;
        }
        text.push_str(&line);
        chars += line.chars().count();
        if chars > TITLE_CHARS {
            break;
        }
    }
    clip(&text)
}

fn clip(full: &str) -> String {
    let (mut title, mut chars) = (String::new(), 0);
    for g in full.graphemes(true) {
        chars += g.chars().count();
        if chars > TITLE_CHARS {
            break;
        }
        title.push_str(g);
    }
    title.truncate(title.trim_end().len());
    title
}

pub(super) fn outline(markdown: &str) -> Vec<Heading> {
    headings(markdown).collect()
}

/// Non-whitespace characters excluding concealed link targets (O(N), zero alloc).
pub(super) fn count(markdown: &str, own: fn(&str) -> bool) -> usize {
    let (bytes, mut shown, mut i) = (markdown.as_bytes(), 0usize, 0);
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x80 {
            shown += usize::from(b != b' ' && !(0x09..=0x0D).contains(&b));
            i += 1;
        } else if matches!(b, 0xC2 | 0xE1 | 0xE2 | 0xE3) {
            let Some(c) = markdown[i..].chars().next() else {
                break;
            };
            shown += usize::from(!c.is_whitespace());
            i += c.len_utf8();
        } else {
            shown += usize::from(b >= 0xC0);
            i += 1;
        }
    }
    if !bytes.contains(&b'[') {
        return shown;
    }
    let mut hidden = 0usize;
    let mut hide = |t: &str| {
        if own(t) {
            hidden += t.chars().count() + 2;
        }
    };
    for line in markdown.lines().filter(|l| l.as_bytes().contains(&b'[')) {
        let (mut double, mut mid, mut paren, mut at) = (
            Ahead::new(line, "]]"),
            Ahead::new(line, "]("),
            Ahead::new(line, ")"),
            0,
        );
        while let Some(rel) = line[at..].find('[') {
            let open = at + rel;
            at = open + 1;
            if line[open..].starts_with("[[") {
                let end = double.from(open + 2);
                if end < line.len() && end > open + 2 {
                    hide(&line[open + 2..end]);
                    at = end + 2;
                } else if end == line.len() && mid.from(at) == line.len() {
                    break;
                }
            } else {
                let m = mid.from(at);
                let end = if m < line.len() {
                    paren.from(m + 2)
                } else {
                    line.len()
                };
                if end == line.len() {
                    match (double.from(at) < line.len())
                        .then(|| line[at..].find("[["))
                        .flatten()
                    {
                        Some(wiki) => at += wiki,
                        None => break,
                    }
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
                let text = inline::rich(&text);
                if !text.text.is_empty() {
                    found.push(Block::Heading(level, text));
                }
            }
            blocks::Block::Text(s) => push_text(&mut found, &s),
            blocks::Block::Code(t) => found.push(Block::Code(t.into())),
            blocks::Block::Quote(lines) => found.push(Block::Quote(sub(&lines))),
            blocks::Block::List(start, items) => found.push(Block::List(
                start,
                items.into_iter().map(|(t, l)| (t, sub(&l))).collect(),
            )),
            blocks::Block::Table(columns, rows) => found.push(Block::Table(
                rows.into_iter()
                    .map(|row| {
                        let mut cells = Vec::with_capacity(columns.min(8));
                        blocks::visit_cells(row, |c| {
                            cells.push(inline::rich(&c));
                            cells.len() < columns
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
    pub fn parse(markdown: &str) -> Self {
        Self {
            blocks: read(
                Blocks::of(blocks::iter_lines(markdown), Some(markdown), false),
                0,
            ),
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
