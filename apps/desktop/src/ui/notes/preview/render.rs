//! Draws a parsed note.
mod passage;

use super::{Block, Item, Open, Picture, inline::Rich};
use crate::ui::kit::{ThemeTokens, check_indicator, divider_h};
use gpui::{
    AnyElement, Div, ElementId, FontWeight, ObjectFit, Pixels, Role, SharedString, Text, div, img,
    prelude::*, px, relative,
};
use passage::Passage;
use std::collections::HashMap;

pub(super) fn page(
    blocks: &[Block],
    pictures: &HashMap<String, Picture>,
    t: ThemeTokens,
    english: bool,
    open: Open,
) -> AnyElement {
    let mut painter = Painter {
        pictures,
        t,
        english,
        open,
        next: 0,
    };
    painter
        .stack(blocks, false)
        .id("note-preview")
        .accessibility_id("note-preview")
        .role(Role::Document)
        .aria_label(painter.label("预览", "Preview"))
        .font_family(t.font_ui)
        .text_size(painter.body())
        .line_height(relative(1.6))
        .text_color(t.text)
        .into_any_element()
}

struct Painter<'a> {
    pictures: &'a HashMap<String, Picture>,
    t: ThemeTokens,
    english: bool,
    open: Open,
    /// Tells apart the elements of one page.
    next: usize,
}

impl Painter<'_> {
    fn label(&self, zh: &'static str, en: &'static str) -> &'static str {
        if self.english { en } else { zh }
    }

    fn id(&mut self, name: &'static str) -> ElementId {
        self.next += 1;
        (name, self.next).into()
    }

    fn body(&self) -> Pixels {
        self.t.text_lg
    }

    /// Room above a block. `tight` is for the inside of a list.
    fn above(&self, before: Option<&Block>, block: &Block, tight: bool) -> Pixels {
        let em = match (before, block) {
            (None, _) => 0.,
            (Some(Block::Heading(..)), Block::Heading(..)) => 0.8,
            (_, Block::Heading(1 | 2, _)) => 1.8,
            (_, Block::Heading(..)) => 1.4,
            (Some(Block::Heading(..)), _) => 0.6,
            (_, Block::Rule) | (Some(Block::Rule), _) => 1.4,
            (_, Block::List { .. }) | (Some(Block::Text(_)), Block::Text(_)) if tight => 0.3,
            _ => 0.8,
        };
        self.body() * em
    }

    fn stack(&mut self, blocks: &[Block], tight: bool) -> Div {
        let mut stack = div().w_full().min_w_0().flex().flex_col();
        let mut before = None;
        for block in blocks {
            let above = self.above(before, block, tight);
            stack = stack.child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex_none()
                    .pt(above)
                    .child(self.block(block)),
            );
            before = Some(block);
        }
        stack
    }

    fn passage(&mut self, text: &Rich, level: Option<u8>) -> Passage {
        let id = self.id("note-text");
        Passage::new(id, text, level, self.t, self.english, self.open.clone())
    }

    fn block(&mut self, block: &Block) -> AnyElement {
        let t = self.t;
        match block {
            Block::Heading(level, text) => {
                let scale = match level {
                    1 => 1.7,
                    2 => 1.25,
                    3 => 1.1,
                    _ => 1.,
                };
                div()
                    .text_size(self.body() * scale)
                    .line_height(relative(1.4))
                    .font_weight(FontWeight::BOLD)
                    .when(*level > 4, |d| d.text_color(t.text_muted))
                    .child(self.passage(text, Some(*level)))
                    .into_any_element()
            }
            Block::Text(text) => self.passage(text, None).into_any_element(),
            Block::Code(text) => div()
                .id(self.id("note-code"))
                .w_full()
                .overflow_x_scroll()
                .restrict_scroll_to_axis()
                .rounded(t.r_md)
                .bg(t.surface)
                .px(t.sp_3)
                .py(t.sp_2)
                .font_family(t.font_mono)
                .text_size(t.text_md)
                .whitespace_nowrap()
                .child(Text::new(self.id("note-code-text"), text.clone()))
                .into_any_element(),
            Block::Quote(blocks) => div()
                .w_full()
                .border_l_2()
                .border_color(t.line_strong)
                .pl(t.sp_3)
                .text_color(t.text_muted)
                .child(self.stack(blocks, false))
                .into_any_element(),
            Block::List { start, items } => self.list(*start, items),
            Block::Table(rows) => self.table(rows),
            Block::Rule => divider_h(t).into_any_element(),
            Block::Picture { digest, caption } => self.picture(digest.as_deref(), caption),
        }
    }

    fn list(&mut self, start: Option<u32>, items: &[Item]) -> AnyElement {
        let t = self.t;
        let body = self.body();
        let number = |at: usize| start.map(|first| first as usize + at);
        // As wide as the last number, so every item starts at the same place.
        let digits = number(items.len()).map_or(0, |last| last.to_string().len());
        let width = body * (0.65 * digits as f32 + 1.2);
        let mut list = div()
            .id(self.id("note-list"))
            .role(Role::List)
            .w_full()
            .flex()
            .flex_col()
            .gap(body * 0.3);
        for (at, item) in items.iter().enumerate() {
            let mark = match (item.task, number(at)) {
                (Some(done), _) => div()
                    .h(body * 1.6)
                    .flex()
                    .items_center()
                    .child(check_indicator(done, t)),
                (None, Some(number)) => div()
                    .text_color(t.text_muted)
                    .child(SharedString::from(format!("{number}."))),
                (None, None) => div().text_color(t.text_muted).child("•"),
            };
            let state = item.task.map(|done| {
                if done {
                    self.label("已完成", "Done")
                } else {
                    self.label("未完成", "Not done")
                }
            });
            let id = self.id("note-item");
            let content = self.stack(&item.body, true);
            list = list.child(
                div()
                    .id(id)
                    .role(Role::ListItem)
                    .when_some(state, |row, state| row.aria_label(state))
                    .w_full()
                    .flex()
                    .items_start()
                    .child(
                        mark.flex_none()
                            .min_w(if item.task.is_some() {
                                t.icon_sm + px(4.) + t.sp_2
                            } else {
                                width
                            })
                            .pr(t.sp_1),
                    )
                    .child(
                        content
                            .flex_1()
                            .when(item.task == Some(true), |d| d.text_color(t.text_muted)),
                    ),
            );
        }
        list.into_any_element()
    }

    fn table(&mut self, rows: &[Vec<Rich>]) -> AnyElement {
        let t = self.t;
        let columns = rows.first().map_or(0, Vec::len);
        let mut grid = div()
            .flex_none()
            .grid()
            .grid_cols_max_content(columns as u16)
            .border_t_1()
            .border_l_1()
            .border_color(t.line);
        for (at, row) in rows.iter().enumerate() {
            for column in 0..columns {
                let text = row.get(column).filter(|cell| !cell.text.is_empty());
                grid = grid.child(
                    div()
                        .max_w(self.body() * 20.)
                        .min_w(self.body() * 3.)
                        .border_r_1()
                        .border_b_1()
                        .border_color(t.line)
                        .px(t.sp_2)
                        .py(t.sp_1)
                        .when(at == 0, |cell| {
                            cell.bg(t.surface).font_weight(FontWeight::BOLD)
                        })
                        .when_some(text, |cell, text| cell.child(self.passage(text, None))),
                );
            }
        }
        div()
            .id(self.id("note-table"))
            .w_full()
            .flex()
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .text_size(t.text_md)
            .child(grid)
            .into_any_element()
    }

    fn picture(&mut self, digest: Option<&str>, caption: &SharedString) -> AnyElement {
        let t = self.t;
        let state = match digest {
            Some(digest) => self.pictures.get(digest).unwrap_or(&Picture::Loading),
            None => &Picture::Missing,
        };
        let gone = self.label("图片不见了", "Picture missing");
        let frame = div()
            .id(self.id("note-picture"))
            .role(Role::Image)
            .w_full()
            .rounded(t.r_md);
        let frame = match state {
            Picture::Ready(image) => {
                let size = image.size(0);
                let (width, height) = (size.width.0 as f32, size.height.0 as f32);
                frame
                    .aria_label(if caption.is_empty() {
                        self.label("图片", "Picture").into()
                    } else {
                        caption.clone()
                    })
                    .max_w(px(width))
                    .aspect_ratio(width.max(1.) / height.max(1.))
                    .child(
                        img(image.clone())
                            .size_full()
                            .object_fit(ObjectFit::Contain)
                            .rounded(t.r_md),
                    )
            }
            Picture::Loading => frame
                .aria_label(self.label("正在读取图片", "Loading picture"))
                .aspect_ratio(16. / 9.)
                .bg(t.surface),
            Picture::Missing => frame
                .aria_label(gone)
                .px(t.sp_3)
                .py(t.sp_4)
                .flex()
                .justify_center()
                .bg(t.surface)
                .text_size(t.text_md)
                .text_color(t.text_dim)
                .child(gone),
        };
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(t.sp_1)
            .child(frame)
            .when(!caption.is_empty(), |d| {
                d.child(
                    div()
                        .text_size(t.text_md)
                        .text_color(t.text_dim)
                        .child(caption.clone()),
                )
            })
            .into_any_element()
    }
}
