//! Page-scoped find. Editing belongs to the native field. A new page,
//! revocation or closing find drops that field and its observation together.
use super::super::{Action, Desktop, Picker};
use super::{
    Appearance, Control, State, ViewerResult, checkpoint_digest,
    find::{Hit, MatchIndex, Outcome},
    navigation::Anchor,
    viewport::Viewport,
};
use crate::ui::input::{Purpose, SingleLine};
use gpui::{App, Context, Entity, Subscription, Window, prelude::*};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct Search {
    field: Entity<SingleLine>,
    _watch: Subscription,
    index: Option<MatchIndex>,
    result: Option<([u8; 32], Outcome)>,
}

impl Search {
    fn result(&self, cx: &App) -> Option<Outcome> {
        let draft = &self.field.read(cx).draft;
        let (query, outcome) = self.result?;
        (draft.error.is_none()
            && draft.mark.is_none()
            && query == checkpoint_digest(&[draft.text.as_bytes()]))
        .then_some(outcome)
    }
}

impl State {
    pub(in crate::ui::plugins::viewers) fn find_field(&self) -> Option<&Entity<SingleLine>> {
        self.search.as_ref().map(|find| &find.field)
    }

    fn origin(&self) -> usize {
        self.viewport
            .anchor()
            .map(|anchor| anchor.byte)
            .or_else(|| self.sections.span().map(|span| span.start))
            .unwrap_or(0)
    }

    pub(super) fn reveal_hit(&mut self, hit: Hit) {
        // A single unbroken line can have several 512-character passages.
        // Switch to full text if the match straddles one of those boundaries.
        if self.sections.index().is_some() {
            let section = self.sections.at_byte(hit.start).filter(|index| {
                self.sections
                    .range(*index)
                    .is_some_and(|span| span.contains(&hit.start) && span.end >= hit.end)
            });
            self.sections.select(section);
        }
        self.changed = false;
        self.viewport = Viewport::resume(Some(Anchor {
            byte: hit.start,
            clipped: 0.,
        }));
    }

    pub(super) fn hit_label(&self, text: &str, hit: Hit, a: Appearance) -> Option<String> {
        let section = self.sections.at_byte(hit.start)?;
        let span = self.sections.range(section)?;
        // A match can start in skipped leading whitespace immediately
        // before the first nonblank 512-character passage.
        let start = span.start;
        let character = text
            .get(span)?
            .grapheme_indices(true)
            .take_while(|(byte, _)| start + *byte <= hit.start)
            .count()
            .max(1);
        let (i, count, passage) = (hit.ordinal, hit.total, section + 1);
        let mut label = if a.english() {
            format!("Match {i} of {count} · Passage {passage}, character {character}")
        } else {
            format!("第 {i} / {count} 处 · 第 {passage} 段，第 {character} 个字符")
        };
        if hit.wrapped {
            label.push_str(a.label(" · 已循环", " · Wrapped"));
        }
        Some(label)
    }

    pub(in crate::ui::plugins::viewers) fn find_feedback(
        &self,
        page: &ViewerResult,
        literal: &str,
        a: Appearance,
        cx: &App,
    ) -> Option<(String, Option<Range<usize>>)> {
        let ViewerResult::Display { text, .. } = page else {
            return None;
        };
        let outcome = self.search.as_ref()?.result(cx)?;
        let message = match outcome {
            Outcome::Empty => a.label("请输入要查找的文字。", "Enter text to find."),
            Outcome::Missing => a.label("本页正文没有匹配项。", "No matches in this page's text."),
            Outcome::Found(hit) => {
                let range = hit.in_literal_str(self.source_range(page)?, literal)?;
                return Some((self.hit_label(text, hit, a)?, Some(range)));
            }
        };
        Some((message.to_owned(), None))
    }
}

impl Picker {
    pub(super) fn find_action(
        &mut self,
        control: Control,
        a: Appearance,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        let Some(ViewerResult::Display { text, .. }) =
            self.active.as_ref().and_then(|active| active.page.as_ref())
        else {
            return;
        };
        if control == Control::Find {
            let field = cx.new(|cx| {
                SingleLine::new(
                    Purpose::ViewerSearch {
                        english: a.english(),
                    },
                    cx,
                )
            });
            // Only invalidate rendering. Typing and IME updates cannot
            // submit, move the viewport or request more guest text.
            let watch = cx.observe(&field, |_, _, cx| cx.notify());
            self.reading.search = Some(Search {
                field,
                _watch: watch,
                index: None,
                result: None,
            });
            self.refocus(Action::Read(control), window, cx);
            return;
        }
        let origin = self.reading.origin();
        let Some(search) = &mut self.reading.search else {
            return;
        };
        let input = search.field.read(cx);
        if input.draft.mark.is_some() {
            return;
        }
        if control == Control::CloseFind {
            self.reading.search = None;
            self.refocus(Action::Back, window, cx);
            return;
        }
        if input.draft.error.is_some() {
            window.focus(&input.focus.clone(), cx);
            return;
        }
        let backward = control == Control::FindPrevious;
        let from = match search.result(cx) {
            Some(Outcome::Found(hit)) if backward => hit.start,
            Some(Outcome::Found(hit)) => hit.end,
            _ => origin,
        };
        let query = input.draft.text.as_str();
        let digest = checkpoint_digest(&[query.as_bytes()]);
        if query.trim().is_empty() {
            search.index = None;
            search.result = Some((digest, Outcome::Empty));
            cx.notify();
            return;
        }
        if !search
            .index
            .as_ref()
            .is_some_and(|idx| idx.matches_query(&digest))
        {
            search.index = MatchIndex::new(text, query);
        }
        let outcome = match &search.index {
            Some(idx) => idx.locate(text, query, from, backward),
            None => Outcome::Empty,
        };
        search.result = Some((digest, outcome));
        if let Outcome::Found(hit) = outcome {
            self.reading.reveal_hit(hit);
        }
        cx.notify();
    }
}
