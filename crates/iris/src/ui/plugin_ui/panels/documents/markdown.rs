//! A preview is a projection of an editor revision. No HTML, external links or
//! user-provided paths are passed to GPUI's image or URL handlers.
use super::*;
use crate::ui::kit::{
    text_buffer::markdown::{Align, Picture},
    text_field::NoteFrame,
};
use gpui::{FontStyle, FontWeight, HighlightStyle, InteractiveText, StyledImage, StyledText};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use std::cell::RefCell;

#[derive(Default)]
pub(super) struct Preview {
    pub show: bool,
    cache: RefCell<Option<(u64, Vec<Block>)>>,
}

#[derive(Clone, Copy, Default)]
struct Style {
    strike: bool,
    strong: bool,
    italic: bool,
    code: bool,
    link: bool,
}

#[derive(Default)]
struct Block {
    text: String,
    cells: Vec<Block>,
    heading: u8,
    quote: bool,
    code: bool,
    styles: Vec<(Range<usize>, Style)>,
    links: Vec<(Range<usize>, u64, Option<String>)>,
    image: Option<(std::path::PathBuf, String)>,
    picture: Picture,
}
impl Block {
    fn push(&mut self, text: &str, style: Style) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        self.styles.push((start..self.text.len(), style));
    }

    fn trim_trailing_newline(&mut self) {
        let new_len = self.text.trim_end_matches('\n').len();
        if new_len != self.text.len() {
            self.text.truncate(new_len);
            self.styles.retain_mut(|(r, _)| {
                r.end = r.end.min(new_len);
                r.start < r.end
            });
            self.links.retain_mut(|(r, _, _)| {
                r.end = r.end.min(new_len);
                r.start < r.end
            });
        }
    }
}

use crate::ui::kit::text_buffer::markdown::{compact_timestamp, time_link, valid_digest};
fn parse(text: &str, timed: bool, dir: Option<&std::path::Path>) -> Vec<Block> {
    let mut blocks = Vec::new();
    if !parse_into(text, timed, dir, Blocks::Preview(&mut blocks)) {
        return vec![Block {
            text: "预览内容过多，请切回原文或拆分笔记".into(),
            ..Default::default()
        }];
    }
    blocks
}

type Excerpt = (u64, Option<String>, String);

enum Blocks<'a> {
    Preview(&'a mut Vec<Block>),
    Transcript {
        rows: &'a mut Vec<Excerpt>,
        pending: Option<(u64, Option<String>)>,
    },
}

impl Blocks<'_> {
    fn push(&mut self, block: Block) {
        match self {
            Self::Preview(blocks) => blocks.push(block),
            Self::Transcript { rows, pending } => {
                if let Some((ms, media)) = pending.take()
                    && block.quote
                    && !block.text.trim().is_empty()
                {
                    rows.push((ms, media, block.text.trim().to_owned()));
                }
                let mut links = block.links.into_iter().peekable();
                while let Some((range, ms, media)) = links.next() {
                    let end = links.peek().map_or(block.text.len(), |next| next.0.start);
                    let words = block.text[range.end..end].trim();
                    if !words.is_empty() {
                        rows.push((ms, media, words.to_owned()));
                    } else if links.peek().is_none() {
                        *pending = Some((ms, media));
                    }
                }
            }
        }
    }
}

fn parse_into(
    text: &str,
    timed: bool,
    dir: Option<&std::path::Path>,
    mut blocks: Blocks<'_>,
) -> bool {
    let mut current = Block::default();
    let mut style = Style::default();
    let mut stack = Vec::new();
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut quote = 0_usize;
    let mut link = None;
    let mut table: Option<Vec<Block>> = None;
    let mut head = false;
    let mut images = 0;
    let mut in_image = false;
    let flush =
        |out: &mut Blocks<'_>, b: &mut Block, link: &mut Option<(usize, u64, Option<String>)>| {
            *link = None;
            b.trim_trailing_newline();
            if !b.text.is_empty() || b.image.is_some() {
                out.push(std::mem::take(b))
            } else {
                *b = Block::default();
            }
        };
    for (index, event) in Parser::new_ext(
        text,
        Options::ENABLE_TASKLISTS
            | Options::ENABLE_TABLES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_MATH,
    )
    .enumerate()
    {
        // Only the preview builds GPUI elements for every block. The virtual
        // transcript consumes one block at a time, with a separate event cap
        // for Markdown expansion (e.g. rows padded to the width of a table).
        let excessive = match &blocks {
            Blocks::Preview(out) => index > 16384 || out.len() >= 1024,
            Blocks::Transcript { .. } => index > 2 * iris_api::TEXT_DOCUMENT_BYTES,
        };
        if excessive || stack.len() > 48 {
            return false;
        }
        match event {
            Event::Start(tag) => {
                stack.push(style);
                match tag {
                    Tag::Heading { level, .. } => {
                        flush(&mut blocks, &mut current, &mut link);
                        current.heading = level as u8;
                        style.strong = true;
                    }
                    Tag::BlockQuote(_) => {
                        flush(&mut blocks, &mut current, &mut link);
                        quote += 1;
                    }
                    Tag::List(start) => {
                        flush(&mut blocks, &mut current, &mut link);
                        lists.push(start);
                    }
                    Tag::Item => {
                        flush(&mut blocks, &mut current, &mut link);
                        let mut prefix = "   ".repeat(lists.len().saturating_sub(1));
                        if let Some(Some(n)) = lists.last_mut() {
                            prefix += &format!("{}. ", *n);
                            *n = n.saturating_add(1)
                        } else {
                            prefix += "• ";
                        }
                        current.push(&prefix, style);
                    }
                    Tag::Strikethrough => style.strike = true,
                    Tag::TableHead | Tag::TableRow => {
                        flush(&mut blocks, &mut current, &mut link);
                        head = matches!(tag, Tag::TableHead);
                        table = Some(vec![]);
                    }
                    Tag::Strong => style.strong = true,
                    Tag::Emphasis => style.italic = true,
                    Tag::CodeBlock(_) => {
                        flush(&mut blocks, &mut current, &mut link);
                        style.code = true;
                        current.code = true;
                    }
                    Tag::Link { dest_url, .. } if timed && !in_image => {
                        if let Some((ms, key)) = time_link(&dest_url) {
                            link = Some((current.text.len(), ms, key));
                            style.link = true;
                        }
                    }
                    Tag::Image { .. } if table.is_some() => {
                        in_image = true;
                        current.push("▧ ", style);
                    }
                    Tag::Image {
                        dest_url, title, ..
                    } => {
                        flush(&mut blocks, &mut current, &mut link);
                        in_image = true;
                        if images < 16
                            && let Some(id) = dest_url
                                .strip_prefix("attachment:")
                                .filter(|s| valid_digest(s))
                            && let Some(dir) = dir
                            && let Some(picture) = Picture::parse(&title)
                        {
                            current.picture = picture;
                            current.image = Some((dir.to_path_buf(), id.to_owned()));
                            images += 1;
                        } else {
                            current.push("〔图片不可用〕", style);
                        }
                    }
                    _ => {}
                }
            }
            Event::End(end) => {
                current.quote |= quote > 0;
                match end {
                    TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::CodeBlock | TagEnd::Item => {
                        flush(&mut blocks, &mut current, &mut link)
                    }
                    TagEnd::List(_) => {
                        flush(&mut blocks, &mut current, &mut link);
                        lists.pop();
                    }
                    TagEnd::BlockQuote(_) => {
                        flush(&mut blocks, &mut current, &mut link);
                        quote = quote.saturating_sub(1);
                    }
                    TagEnd::Link => {
                        if let Some((start, ms, key)) = link.take()
                            && start < current.text.len()
                        {
                            current.links.push((start..current.text.len(), ms, key));
                        }
                    }
                    TagEnd::TableCell => {
                        link = None;
                        current.trim_trailing_newline();
                        if matches!(blocks, Blocks::Transcript { .. }) {
                            // A quote outside a table cannot complete a link inside it.
                            blocks.push(std::mem::take(&mut current));
                        } else if let Some(cells) = &mut table {
                            cells.push(std::mem::take(&mut current));
                        }
                    }
                    TagEnd::TableHead | TagEnd::TableRow => {
                        link = None;
                        blocks.push(Block {
                            cells: table.take().unwrap_or_default(),
                            heading: if head { 4 } else { 0 },
                            ..Default::default()
                        });
                    }
                    TagEnd::Image => {
                        in_image = false;
                        if table.is_none() {
                            flush(&mut blocks, &mut current, &mut link);
                        }
                    }
                    _ => {}
                }
                style = stack.pop().unwrap_or_default();
            }
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => {
                if link.is_some() && matches!(blocks, Blocks::Preview(_)) {
                    current.push(&compact_timestamp(&s), style);
                } else if current.image.is_none() || s.as_ref() != "视频帧" {
                    current.push(&s, style);
                }
            }
            Event::Code(s) | Event::InlineMath(s) | Event::DisplayMath(s) => current.push(
                &s,
                Style {
                    code: true,
                    ..style
                },
            ),
            Event::SoftBreak | Event::HardBreak => {
                if !current.text.is_empty() {
                    current.push("\n", style)
                }
            }
            Event::TaskListMarker(done) => current.push(if done { "☑ " } else { "☐ " }, style),
            Event::Rule => {
                flush(&mut blocks, &mut current, &mut link);
                current.push("────────", style);
                flush(&mut blocks, &mut current, &mut link);
            }
            _ => {}
        }
    }
    flush(&mut blocks, &mut current, &mut link);
    true
}

pub(super) fn render(
    model: &Entity<WindowShell>,
    d: &Document,
    width: f32,
    cx: &App,
) -> AnyElement {
    let shell = model.read(cx);
    let t = ThemeTokens::of(cx);
    let loc = shell.ui_locale();
    let session = d.info.id;
    let revision = d.revision(shell);
    let mut cache = d.preview.cache.borrow_mut();
    if cache.as_ref().is_none_or(|(r, _)| *r != revision) {
        let dir = notebook::asset_dir(shell, d);
        let source = shell.text_inputs.form_fields[&d.key].text();
        *cache = Some((
            revision,
            parse(
                source,
                d.info.markdown.is_some_and(|m| m.time_links),
                dir.as_deref(),
            ),
        ));
    }
    let blocks = &cache.as_ref().unwrap().1;
    let mut body = vstack(7.)
        .h_full()
        .id(("markdown", session.0))
        .flex_1()
        .min_w_0()
        .min_h_0()
        .px(px(8.))
        .py(px(6.))
        .overflow_y_scroll()
        .when(blocks.is_empty(), |s| {
            s.text_color(t.text_dim)
                .child(loc.pick("还没写内容", "Nothing written yet"))
        });
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let first_link = std::cell::OnceCell::new();
    let rich_text = |b: &Block, i: usize, col: usize| {
        let styled =
            StyledText::new(b.text.clone()).with_highlights(b.styles.iter().map(|(r, s)| {
                (
                    r.clone(),
                    HighlightStyle {
                        strikethrough: s.strike.then_some(gpui::StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        }),
                        font_weight: s.strong.then_some(FontWeight::BOLD),
                        font_style: s.italic.then_some(FontStyle::Italic),
                        color: s.link.then_some(t.accent.into()),
                        background_color: s.code.then_some(t.hover.into()),
                        ..Default::default()
                    },
                )
            }));
        if b.links.is_empty() {
            styled.into_any_element()
        } else {
            #[cfg(any(debug_assertions, feature = "devtools"))]
            if d.info.local.is_some() && i == 0 && col == 0 {
                let _ = first_link.set((styled.layout().clone(), b.links[0].0.clone()));
            }
            let weak = model.downgrade();
            let links = b.links.clone();
            let ranges = links.iter().map(|l| l.0.clone()).collect();
            InteractiveText::new(format!("md-link-{}-{i}-{col}", session.0), styled)
                .on_click(ranges, move |i, _, app| {
                    let Some((_, ms, key)) = links.get(i) else {
                        return;
                    };
                    let _ = weak.update(app, |shell, cx| {
                        if shell
                            .panels
                            .docs
                            .get(&session)
                            .is_some_and(|d| d.revision(shell) == revision)
                        {
                            shell.note_seek(session, *ms, key.as_deref(), cx);
                        }
                    });
                })
                .into_any_element()
        }
    };
    for (i, b) in blocks.iter().enumerate() {
        if !b.cells.is_empty() {
            let mut row = hstack(1.).w_full().min_w_0().flex_none().bg(t.hover);
            for (col, cell) in b.cells.iter().enumerate() {
                row = row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .p(px(5.))
                        .bg(if b.heading > 0 {
                            t.selected
                        } else {
                            t.window_bg
                        })
                        .child(rich_text(cell, i, col)),
                );
            }
            body = body.child(row);
            continue;
        }
        let text = rich_text(b, i, 0);
        if let Some((dir, digest)) = &b.image {
            let scale = b.picture.percent as f32 / 100.;
            let key = (dir.clone(), digest.clone(), b.picture.crop);
            let image = gpui::img(move |w: &mut Window, cx: &mut App| {
                w.use_asset::<NoteFrame>(&key, cx).map(|img| {
                    img.ok_or_else(|| gpui::ImageCacheError::Asset("Frame unavailable".into()))
                })
            })
            .with_fallback(move || {
                div()
                    .child(loc.pick("图片不见了", "Image unavailable"))
                    .into_any_element()
            })
            .object_fit(gpui::ObjectFit::Contain)
            .w_full()
            .rounded(px(6.))
            .h(px((((width - 16.) * 0.5625).max(1.)
                * b.picture.crop.ratio())
            .min(480.)
                * scale));
            body = body.child(
                div()
                    .w_full()
                    .flex()
                    .flex_none()
                    .when(b.picture.align == Align::Center, |d| d.justify_center())
                    .when(b.picture.align == Align::Right, |d| d.justify_end())
                    .child(
                        vstack(4.)
                            .w(gpui::relative(scale))
                            .min_w_0()
                            .child(image)
                            .text_center()
                            .text_size(t.text_sm)
                            .text_color(t.text_dim)
                            .when(!b.text.is_empty(), |d| d.child(text)),
                    ),
            );
            continue;
        }
        let font = match b.heading {
            1 => t.text_lg + px(6.),
            2 => t.text_lg + px(3.),
            3.. => t.text_lg,
            _ => t.text_md,
        };
        let paragraph = vstack(4.);
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let paragraph = if i == 0
            && let Some((layout, span)) = first_link.get().cloned()
        {
            let controls = d.controls.clone();
            paragraph.on_children_prepainted(move |_, window, _| {
                if let Some(start) = layout.position_for_index(span.start)
                    && let Some(end) = layout.position_for_index(span.end)
                    && start.y == end.y
                {
                    let size = gpui::size(end.x - start.x, layout.line_height());
                    controls.record("preview-link", gpui::Bounds::new(start, size), window);
                }
            })
        } else {
            paragraph
        };
        body = body.child(
            paragraph
                .w_full()
                .min_w_0()
                .flex_none()
                .text_size(font)
                .line_height(font * 1.5)
                .when(b.quote, |s| {
                    s.pl(px(9.))
                        .border_l_1()
                        .border_color(t.text_faint)
                        .text_color(t.text_muted)
                })
                .when(b.code, |s| s.p(px(7.)).bg(t.hover).rounded(t.radius_sm))
                .child(text),
        );
    }
    body.into_any_element()
}

/// Use the same Markdown parser as the preview. A subtitle or transcript quote
/// belongs to the preceding timestamp, never to a timestamp in a code block.
pub(super) fn excerpts(text: &str) -> Vec<Excerpt> {
    let mut rows = Vec::new();
    if !parse_into(
        text,
        true,
        None,
        Blocks::Transcript {
            rows: &mut rows,
            pending: None,
        },
    ) {
        rows.clear();
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_compacts_only_timestamp_links_and_keeps_exact_targets() {
        let blocks = parse("[00:11:40.250](#t=700250) 00:11:40.250", true, None);
        assert_eq!(blocks[0].text, "11:40 00:11:40.250");
        assert_eq!(blocks[0].links, vec![(0..5, 700250, None)]);
    }
    #[test]
    fn reading_excerpts_use_real_links_and_preserve_chinese_quotes() {
        assert_eq!(
            excerpts("[1](#t=1000) 笔记\n\n[2](#t=2000)\n> 一句字幕\n\n`[3](#t=3000)`"),
            vec![(1000, None, "笔记".into()), (2000, None, "一句字幕".into())]
        );
    }
    #[test]
    fn transcript_outlives_the_preview_budget_and_respects_block_boundaries() {
        let mut text = "[时间](#t=12) **原文**\n\n".repeat(3000);
        text.push_str("[时间](#t=42)\n> 摘录\n\n[空](#t=88)\n\n普通段落\n\n> 无关引用\n");
        let preview = parse(&text, true, None);
        assert_eq!(preview.len(), 1);
        assert!(preview[0].links.is_empty());
        let rows = excerpts(&text);
        assert_eq!(rows.len(), 3001);
        assert_eq!(rows[2999], (12, None, "原文".into()));
        assert_eq!(rows[3000], (42, None, "摘录".into()));
        assert_eq!(
            excerpts("| A | B |\n|---|---|\n| [a](#t=3) 三 | [b](#t=4) |\n\n> 另起一行"),
            vec![(3, None, "三".into())]
        );
    }

    #[test]
    fn table_preserves_time_links_and_image_labels() {
        let blocks = parse(
            "| 时间 | 帧 |\n|---|---|\n| [回看](#t=123) | ![图](file:///x) |",
            true,
            None,
        );
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[1].cells[0].links[0].1, 123);
        assert_eq!(blocks[1].cells[1].text, "▧ 图");
    }
    #[test]
    fn table_and_strike_preview() {
        let blocks = parse("| A | B |\n|---|---|\n| 一 | 二 |\n\n~~删除~~", false, None);
        assert_eq!(
            blocks[0]
                .cells
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>(),
            ["A", "B"]
        );
        assert_eq!(
            blocks[1]
                .cells
                .iter()
                .map(|b| b.text.as_str())
                .collect::<Vec<_>>(),
            ["一", "二"]
        );
        assert!(blocks[2].styles[0].1.strike);
    }
    #[test]
    fn syntax_links_and_unsafe_images() {
        let blocks = parse(
            "# 主题\n\n> **粗体** *细节*\n\n- [x] [跳转](#t=123)\n\n`[字](#t=1)`\n\n![a](file:///private)\n\n```rs\nfn main() {}\n```",
            true,
            None,
        );
        assert_eq!(blocks[0].heading, 1);
        assert!(blocks[1].quote && blocks[1].styles.iter().any(|s| s.1.strong));
        assert!(blocks.iter().any(|b| b.code));
        assert_eq!(blocks.iter().flat_map(|b| &b.links).count(), 1);
        assert!(blocks.iter().all(|b| b.image.is_none()));
        assert!(time_link("#t=-1").is_none());
        assert!(time_link("#t=5&media=foo").is_none());
        assert!(parse("[跳转](#t=1)", false, None)[0].links.is_empty());
        assert!(!valid_digest(&"../".repeat(24)));
    }

    #[test]
    fn inline_link_and_multibyte_span_trailing_newline_before_image_or_flush_stay_in_bounds() {
        let assert_valid_blocks = |blocks: &[Block]| {
            for b in blocks {
                for (r, _) in &b.styles {
                    assert!(r.start < r.end && r.end <= b.text.len(), "bad style {r:?}");
                    assert!(b.text.is_char_boundary(r.start) && b.text.is_char_boundary(r.end));
                }
                for (r, _, _) in &b.links {
                    assert!(r.start < r.end && r.end <= b.text.len(), "bad link {r:?}");
                    assert!(b.text.is_char_boundary(r.start) && b.text.is_char_boundary(r.end));
                }
            }
        };

        // 1. Inline timestamp link ending in `\n` right before inline `![pic](x)`.
        let src_link_nl = "[00:01\n](#t=1000)![pic](x)\n\n[00:02](#t=2000)\n![pic2](x)\n> 摘录";
        let blocks = parse(src_link_nl, true, None);
        assert_valid_blocks(&blocks);
        assert_eq!(&blocks[0].text[blocks[0].links[0].0.clone()], "00:01");
        assert!(excerpts(src_link_nl).is_empty());

        // 2. Empty-after-trim link `[\n](#t=1000)` before image prunes empty link cleanly.
        let only_nl_link = "[\n](#t=1000)![pic](x)";
        let blocks_only_nl = parse(only_nl_link, true, None);
        assert_valid_blocks(&blocks_only_nl);
        assert!(blocks_only_nl.iter().all(|b| b.links.is_empty()));
        assert!(excerpts(only_nl_link).is_empty());

        // 3. Multi-byte style span ending in `\n` shrinks by 1 byte instead of popping the whole span.
        let mut blk = Block::default();
        blk.push(
            "粗体文字\n",
            Style {
                strong: true,
                ..Default::default()
            },
        );
        blk.links.push((0..blk.text.len(), 500, None));
        blk.trim_trailing_newline();
        assert_eq!(blk.text, "粗体文字");
        assert_eq!(blk.styles.len(), 1);
        assert_eq!(blk.styles[0].0, 0.."粗体文字".len());
        assert!(blk.styles[0].1.strong);
        assert_eq!(blk.links[0].0, 0.."粗体文字".len());

        // 4. Link wrapping an inline image / interrupted across block flush resets `link = None`.
        let wrapped_img = "[前缀 ![pic](x) 后缀文字](#t=3000)";
        let wrapped_blocks = parse(wrapped_img, true, None);
        assert_valid_blocks(&wrapped_blocks);
        assert!(wrapped_blocks.iter().all(|b| b.links.is_empty()));
        assert!(excerpts(wrapped_img).is_empty());
    }
}
