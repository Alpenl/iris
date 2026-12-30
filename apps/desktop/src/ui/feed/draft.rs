//! Window-only scratch text. Editing never posts, starts playback or selects
//! a new provider. Revalidate the exact row before accepting native actions.
use super::Desktop;
use crate::ui::{
    input::{Purpose, SingleLine},
    kit::{
        self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, command_button,
        icons,
    },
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
                      variant: ButtonVariant,
                      glyph: Glyph| {
            let origin = handle.clone();
            let icon_color = if variant == ButtonVariant::Primary {
                t.on_accent
            } else {
                t.text_dim
            };
            kit::style_button(
                command_button(id, label, handle, cx, move |host, window, cx| {
                    host.finish_feed_draft(&origin, window, cx);
                }),
                ButtonStyle::new(variant, ButtonSize::Md),
                t,
            )
            .child(icons::render(glyph, IconSize::Sm, icon_color, t))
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
                .child(kit::modal_header(
                    title,
                    None,
                    Some(kit::keycap("Esc", t).into_any_element()),
                    t,
                ))
                .child(
                    div()
                        .id("feed-draft-body")
                        .w_full()
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .p(px(14.))
                        .flex()
                        .flex_col()
                        .gap(t.sp_3)
                        .child(
                            div()
                                .w_full()
                                .px(px(10.))
                                .py(px(8.))
                                .rounded(t.r_sm)
                                .bg(t.bg)
                                .border_1()
                                .border_color(t.line)
                                .text_size(t.text_sm)
                                .line_height(relative(1.4))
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
                            &self.keep,
                            "feed-draft-keep",
                            a.label("保留草稿", "Keep draft"),
                            ButtonVariant::Primary,
                            Glyph::Check,
                        ))
                        .child(button(
                            &self.discard,
                            "feed-draft-discard",
                            a.label("放弃本次修改", "Discard changes"),
                            ButtonVariant::Secondary,
                            Glyph::Close,
                        )),
                ),
            )
            .into_any_element()
    }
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
        if panel.reading.active != lane
            || !source.current(editor.version, editor.target)
            || panel.reading.views[lane].locator(source) != Some(editor.target)
        {
            return;
        }
        let input = &editor.field.read(cx).draft;
        if input.mark.is_some() {
            return;
        }
        if origin == &editor.keep {
            if input.error.is_some()
                || panel.reading.views[lane]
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
        } else if origin != &editor.discard {
            return;
        }
        panel.editor = None;
        for i in 0..panel.count() {
            panel.scroll(i);
        }
        window.focus(&panel.focus[lane], cx);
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
        if editor.field.read(cx).draft.mark.is_some()
            || key.modifiers.platform
            || key.modifiers.control
            || key.modifiers.alt
        {
            return;
        }
        match key.key.as_str() {
            "tab" | "f6" => {
                let chain = [&editor.focus, &editor.keep, &editor.discard];
                let index = chain
                    .iter()
                    .position(|handle| handle.is_focused(window))
                    .unwrap_or(0);
                let next = (index + if key.modifiers.shift { 2 } else { 1 }) % chain.len();
                window.focus(chain[next], cx);
            }
            "escape" if !event.is_held => self.finish_feed_draft(&editor.keep.clone(), window, cx),
            "enter" if !event.is_held && editor.focus.is_focused(window) => {
                self.finish_feed_draft(&editor.keep.clone(), window, cx)
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
