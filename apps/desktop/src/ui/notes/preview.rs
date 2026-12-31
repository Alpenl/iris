//! Reading a note: its title, its outline, and a formatted view.
mod blocks;
mod inline;
mod render;
#[cfg(test)]
mod tests;

use crate::ui::kit::ThemeTokens;
use blocks::Blocks;
use gpui::{AnyElement, App, RenderImage, SharedString, Window};
use inline::{Piece, Rich};
use std::{
    collections::{HashMap, HashSet},
    rc::Rc,
    sync::Arc,
};
use unicode_segmentation::UnicodeSegmentation;

/// Receives the target of the link that was followed.
type Open = Rc<dyn Fn(&str, &mut Window, &mut App)>;

const TITLE_CHARS: usize = 80;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Heading {
    pub level: u8,
    pub text: String,
    /// Byte offset of the line in the source.
    pub offset: usize,
}

#[derive(Clone)]
pub(super) enum Picture {
    Loading,
    Missing,
    Ready(Arc<RenderImage>),
}

/// Headings inside quotes and lists belong to those, not to the note.
fn headings(markdown: &str) -> impl Iterator<Item = Heading> + '_ {
    Blocks::new(blocks::lines(markdown)).filter_map(|block| match block {
        blocks::Block::Heading {
            level,
            text,
            offset,
        } => {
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

/// The first heading, else the first line with words, else the first line with
/// anything. Empty for an empty note.
pub(super) fn title(markdown: &str) -> String {
    let full = headings(markdown).next().map(|h| h.text).or_else(|| {
        let lines = blocks::lines(markdown);
        let first = |read: fn(&str) -> String| {
            lines
                .iter()
                .filter_map(|line| blocks::bare(line.text))
                .map(read)
                .find(|text| !text.is_empty())
        };
        first(inline::words).or_else(|| first(inline::plain))
    });
    clip(&full.unwrap_or_default())
}

/// What follows the title on one line, to tell notes of the same name apart.
pub(super) fn excerpt(markdown: &str, title: &str) -> String {
    let mut text = String::new();
    let mut named = false;
    for line in blocks::lines(markdown) {
        let line = blocks::bare(line.text).map(inline::plain);
        let Some(line) = line.filter(|line| !line.is_empty()) else {
            continue;
        };
        if !named && clip(&line) == title {
            named = true;
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&line);
        if text.chars().count() > TITLE_CHARS {
            break;
        }
    }
    clip(&text)
}

fn clip(full: &str) -> String {
    let mut title = String::new();
    let mut chars = 0;
    // Whole graphemes, so an emoji is never cut in half.
    for grapheme in full.graphemes(true) {
        chars += grapheme.chars().count();
        if chars > TITLE_CHARS {
            break;
        }
        title.push_str(grapheme);
    }
    title.truncate(title.trim_end().len());
    title
}

pub(super) fn outline(markdown: &str) -> Vec<Heading> {
    headings(markdown).collect()
}

/// Characters other than white space, without the targets nobody sees.
pub(super) fn count(markdown: &str, own: fn(&str) -> bool) -> usize {
    let hidden = |line: &str| -> usize {
        iris_editor::links(line)
            .iter()
            .filter(|link| own(&link.target))
            .map(|link| link.target.chars().count() + 2)
            .sum()
    };
    let shown = markdown.chars().filter(|c| !c.is_whitespace()).count();
    shown.saturating_sub(markdown.lines().map(hidden).sum())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Item {
    task: Option<bool>,
    body: Vec<Block>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Block {
    Heading(u8, Rich),
    Text(Rich),
    Code(SharedString),
    Quote(Vec<Block>),
    List {
        start: Option<u32>,
        items: Vec<Item>,
    },
    Table(Vec<Vec<Rich>>),
    Rule,
    Picture {
        digest: Option<String>,
        caption: SharedString,
    },
}

fn read(lines: Vec<blocks::Line<'_>>, depth: usize) -> Vec<Block> {
    let mut found = Vec::new();
    if depth > blocks::DEPTH {
        for line in lines {
            found.extend(text(line.text));
        }
        return found;
    }
    for block in Blocks::new(lines) {
        match block {
            blocks::Block::Heading { level, text, .. } => {
                let text = inline::rich(&text);
                if !text.text.is_empty() {
                    found.push(Block::Heading(level, text));
                }
            }
            blocks::Block::Text(source) => found.extend(text(&source)),
            blocks::Block::Code(text) => found.push(Block::Code(text.into())),
            blocks::Block::Quote(lines) => found.push(Block::Quote(read(lines, depth + 1))),
            blocks::Block::List { start, items } => found.push(Block::List {
                start,
                items: items
                    .into_iter()
                    .map(|item| Item {
                        task: item.task,
                        body: read(item.lines, depth + 1),
                    })
                    .collect(),
            }),
            blocks::Block::Table(rows) => found.push(Block::Table(
                rows.iter()
                    .map(|row| row.iter().map(|cell| inline::rich(cell)).collect())
                    .collect(),
            )),
            blocks::Block::Rule => found.push(Block::Rule),
        }
    }
    found
}

fn text(source: &str) -> impl Iterator<Item = Block> {
    inline::pieces(source).into_iter().map(|piece| match piece {
        Piece::Text(text) => Block::Text(text),
        Piece::Picture { digest, caption } => Block::Picture { digest, caption },
    })
}

fn collect(blocks: &[Block], seen: &mut HashSet<String>, found: &mut Vec<String>) {
    for block in blocks {
        match block {
            Block::Picture {
                digest: Some(digest),
                ..
            } if seen.insert(digest.clone()) => found.push(digest.clone()),
            Block::Quote(inner) => collect(inner, seen, found),
            Block::List { items, .. } => {
                for item in items {
                    collect(&item.body, seen, found);
                }
            }
            _ => {}
        }
    }
}

/// Parsed once per revision and kept by the view.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Page {
    blocks: Vec<Block>,
}

impl Page {
    pub fn parse(markdown: &str) -> Self {
        Self {
            blocks: read(blocks::lines(markdown), 0),
        }
    }

    /// Digests of attached pictures, in order.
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
