//! Window-only scratch text. Editing never posts, starts playback or selects
//! a new provider. Revalidate the exact row before accepting native actions.
use super::Desktop;
use crate::ui::{
    input::{Purpose, SingleLine},
    kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, command_button},
};
use gpui::{
    AnyElement, AppContext, Context, Entity, FocusHandle, KeyDownEvent, Window, div, prelude::*,
    px, relative,
};
use iris_app::feed::{Locator, Version};

pub(super) struct Editor {
    lane: usize,
    target: Locator,
    version: Version,
    field: Entity<SingleLine>,
    focus: FocusHandle,
    keep: FocusHandle,
    discard: FocusHandle,
}

impl Editor {
    pub fn render(&self, a: Appearance, cx: &Context<Desktop>) -> AnyElement {
        let title = if a.english() {
            format!("Draft for row #{}", self.target.occurrence)
        } else {
            format!("第 {} 条的临时草稿", self.target.occurrence)
        };
        let t = a.tokens();
        let scale = t.ui_scale.max(1.);
        let button = |handle: &FocusHandle,
                      id: &'static str,
                      label: &'static str,
                      variant: ButtonVariant| {
            let origin = handle.clone();
            kit::style_button(
                command_button(id, label, handle, cx, move |host, window, cx| {
                    host.finish_feed_draft(&origin, window, cx);
                }),
                ButtonStyle::new(variant, ButtonSize::Md),
                t,
            )
            .child(label)
        };
        kit::modal_backdrop("feed-draft-backdrop", px(0.), t)
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                kit::modal_card(
                    "feed-draft-dialog",
                    title.clone(),
                    (540. * scale).round(),
                    (420. * scale).round(),
                    false,
                    t,
                )
                .max_h(relative(0.96))
                .accessibility_id("feed-draft-dialog")
                .font_family(t.font_ui)
                .text_size(t.text_md)
                .text_color(t.text)
                .child(kit::modal_header(None, title, None, None, t))
                .child(
                    kit::modal_body("feed-draft-body", None, t)
                        .child(
                            div()
                                .w_full()
                                .text_size(t.text_sm)
                                .line_height(relative(1.5))
                                .text_color(t.text_dim)
                                .child(a.label(
                                    "草稿只在本窗口的当前视图中保留。移除此行或关闭窗口会清除草稿。清空文字后保留可删除草稿。",
                                    "Drafts stay in this view of this window. Removing the row or closing the window clears its draft. Keep an empty draft to delete it.",
                                )),
                        )
                        .child(self.field.clone()),
                )
                .child(
                    kit::modal_footer(t)
                        .child(button(
                            &self.discard,
                            "feed-draft-discard",
                            a.label("放弃本次修改", "Discard changes"),
                            ButtonVariant::Secondary,
                        ))
                        .child(button(
                            &self.keep,
                            "feed-draft-keep",
                            a.label("保留草稿", "Keep draft"),
                            ButtonVariant::Primary,
                        )),
                ),
            )
            .into_any_element()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DraftKeyAction {
    FocusNext,
    FocusPrev,
    Keep,
    Discard,
}

fn classify_draft_key(
    key: &str,
    shift: bool,
    is_held: bool,
    input_focused: bool,
    composing: bool,
    has_modifier: bool,
) -> Option<DraftKeyAction> {
    if composing || has_modifier {
        return None;
    }
    match key {
        "tab" | "f6" => Some(if shift {
            DraftKeyAction::FocusPrev
        } else {
            DraftKeyAction::FocusNext
        }),
        "escape" if !is_held => Some(DraftKeyAction::Discard),
        "enter" if !is_held && input_focused => Some(DraftKeyAction::Keep),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FinishDecision {
    Ignore,
    Keep,
    Discard,
}

fn decide_finish(
    is_keep: bool,
    is_discard: bool,
    target_current: bool,
    composing: bool,
    has_error: bool,
) -> FinishDecision {
    if is_discard {
        return FinishDecision::Discard;
    }
    if is_keep && target_current && !composing && !has_error {
        return FinishDecision::Keep;
    }
    FinishDecision::Ignore
}

impl Desktop {
    pub(super) fn open_feed_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.feed else { return };
        let lane = panel.reading.active;
        let view = &panel.reading.views[lane];
        let feed = &panel.reading.source;
        let Some(target) = view.locator(feed) else {
            return;
        };
        let Ok(index) = feed.resolve(target) else {
            return;
        };
        let text = view.draft(feed, feed.rows()[index]).unwrap_or_default();
        let field = cx.new(|cx| {
            let mut field = SingleLine::new(
                Purpose::FeedDraft {
                    english: self.appearance.english(),
                },
                cx,
            );
            field.draft.edit(None, text, false, None);
            field
        });
        let focus = field.read(cx).focus.clone();
        window.focus(&focus, cx);
        panel.editor = Some(Editor {
            lane,
            target,
            version: feed.version(),
            field,
            focus,
            keep: cx.focus_handle(),
            discard: cx.focus_handle(),
        });
        panel.capture();
        cx.notify();
    }

    fn finish_feed_draft(
        &mut self,
        origin: &FocusHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.feed_live() || !window.is_window_active() || !window.is_visible() {
            return;
        }
        let Some(panel) = &mut self.feed else { return };
        let Some(editor) = &panel.editor else { return };
        let lane = editor.lane;
        let source = &panel.reading.source;
        let target_current = panel.reading.active == lane
            && source.current(editor.version, editor.target)
            && panel.reading.views[lane].locator(source) == Some(editor.target);
        let input = &editor.field.read(cx).draft;
        let decision = decide_finish(
            origin == &editor.keep,
            origin == &editor.discard,
            target_current,
            input.mark.is_some(),
            input.error.is_some(),
        );
        let focus_lane = match decision {
            FinishDecision::Ignore => return,
            FinishDecision::Discard => panel.reading.active,
            FinishDecision::Keep => {
                if panel.reading.views[lane]
                    .keep_draft(source, editor.target, &input.text)
                    .is_err()
                {
                    return;
                }
                panel.status = Some(if input.text.is_empty() {
                    self.appearance
                        .label("已清除当前条目的草稿", "Draft cleared for this row")
                } else {
                    self.appearance
                        .label("已在当前视图中保留草稿", "Draft kept in this view")
                });
                lane
            }
        };
        panel.editor = None;
        for i in 0..panel.count() {
            panel.scroll(i);
        }
        window.focus(&panel.focus[focus_lane], cx);
        self.sync_feed_previews(window, cx);
        cx.notify();
    }

    pub(super) fn feed_draft_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.feed.as_ref().and_then(|panel| panel.editor.as_ref()) else {
            return;
        };
        let key = &event.keystroke;
        let Some(action) = classify_draft_key(
            key.key.as_str(),
            key.modifiers.shift,
            event.is_held,
            editor.focus.is_focused(window),
            editor.field.read(cx).draft.mark.is_some(),
            key.modifiers.platform || key.modifiers.control || key.modifiers.alt,
        ) else {
            return;
        };
        match action {
            DraftKeyAction::FocusNext | DraftKeyAction::FocusPrev => {
                let chain = [&editor.focus, &editor.discard, &editor.keep];
                let index = chain
                    .iter()
                    .position(|handle| handle.is_focused(window))
                    .unwrap_or(0);
                let step = if action == DraftKeyAction::FocusPrev {
                    2
                } else {
                    1
                };
                window.focus(chain[(index + step) % chain.len()], cx);
            }
            DraftKeyAction::Keep => self.finish_feed_draft(&editor.keep.clone(), window, cx),
            DraftKeyAction::Discard => self.finish_feed_draft(&editor.discard.clone(), window, cx),
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ir056_escape_discards_even_with_validation_error_while_enter_keeps_valid_focused_input() {
        // Counterexample 1: Escape routes to Discard (never Keep), regardless of input focus.
        assert_eq!(
            classify_draft_key("escape", false, false, true, false, false),
            Some(DraftKeyAction::Discard)
        );
        assert_eq!(
            classify_draft_key("escape", false, false, false, false, false),
            Some(DraftKeyAction::Discard)
        );

        // Counterexample 2: Validation error (e.g. >512B or control char) or stale target never
        // traps Discard, while still blocking Keep.
        assert_eq!(
            decide_finish(false, true, true, false, true),
            FinishDecision::Discard
        );
        assert_eq!(
            decide_finish(false, true, false, false, true),
            FinishDecision::Discard
        );
        assert_eq!(
            decide_finish(true, false, true, false, true),
            FinishDecision::Ignore
        );
        assert_eq!(
            decide_finish(true, false, false, false, false),
            FinishDecision::Ignore
        );
        assert_eq!(
            decide_finish(true, false, true, true, false),
            FinishDecision::Ignore
        );

        // Normal controls: Enter keeps when focused and valid; Tab/F6 cycle; composing/held/mods ignored.
        assert_eq!(
            classify_draft_key("enter", false, false, true, false, false),
            Some(DraftKeyAction::Keep)
        );
        assert_eq!(
            classify_draft_key("enter", false, false, false, false, false),
            None
        );
        assert_eq!(
            decide_finish(true, false, true, false, false),
            FinishDecision::Keep
        );
        assert_eq!(
            classify_draft_key("escape", false, true, true, false, false),
            None
        );
        assert_eq!(
            classify_draft_key("escape", false, false, true, true, false),
            None
        );
        assert_eq!(
            classify_draft_key("escape", false, false, true, false, true),
            None
        );
        assert_eq!(
            classify_draft_key("tab", false, false, true, false, false),
            Some(DraftKeyAction::FocusNext)
        );
        assert_eq!(
            classify_draft_key("f6", true, false, false, false, false),
            Some(DraftKeyAction::FocusPrev)
        );
    }
}
