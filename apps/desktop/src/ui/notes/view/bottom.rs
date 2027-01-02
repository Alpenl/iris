//! What lies below the text: insert buttons, notices and how the note stands.
use super::super::{Insert, NotesEvent};
use super::{
    MEASURE, NotesView, keys,
    parts::{PAD, focus, hrow},
    text::grouped,
};
use crate::ui::{
    home,
    kit::{self, BannerTone, Button, ThemeTokens},
    tools::follows,
};
use gpui::{AnyElement, Context, Div, SharedString, Stateful, Window, div, prelude::*, px};
use iris_app::resume::clock;
use std::path::Path;

impl NotesView {
    pub(super) fn pill(
        &self,
        id: &'static str,
        label: &'static str,
        hint: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        act: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + Clone + 'static,
    ) -> Stateful<Div> {
        let t = self.appearance.tokens();
        let button = Button::surface(id, label, None, None, t)
            .accessibility_id(id)
            .focus_handle(&focus(window, id, cx))
            .tooltip(kit::tooltip_view(t, label, hint))
            .on_activate(cx, act);
        kit::style_pill_button(button, t).child(label)
    }

    fn insert_buttons(&self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let a = self.appearance;
        let kinds = self
            .media
            .as_ref()
            .map_or(&[][..], |m| keys::inserts(m.kind));
        kinds
            .iter()
            .map(|&insert| {
                let (id, zh, en) = match insert {
                    Insert::Time => ("notes-insert-time", "插入时间", "Insert time"),
                    Insert::Frame => ("notes-insert-frame", "插入画面", "Insert frame"),
                    Insert::Caption => ("notes-insert-caption", "插入字幕", "Insert caption"),
                    Insert::Point => ("notes-insert-point", "标记位置", "Mark a point"),
                };
                let hint = Some(keys::insert_hint(insert));
                self.pill(id, a.label(zh, en), hint, window, cx, move |_, _, cx| {
                    cx.emit(NotesEvent::Insert(insert))
                })
                .into_any_element()
            })
            .collect()
    }

    pub(super) fn render_notice(&self, t: ThemeTokens) -> Option<Div> {
        let (message, tone) = self.notice.clone()?;
        Some(banner_strip(t).child(kit::status_banner("notes-notice", message, tone, t)))
    }

    pub(super) fn render_damaged(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let tab = self.active().filter(|tab| tab.damaged)?;
        let (a, id, name, retire) = (
            self.appearance,
            tab.id,
            "notes-save-copy",
            "notes-save-copy-retire",
        );
        let t = a.tokens();
        Some(
            banner_strip(t)
                .flex()
                .items_center()
                .gap(t.sp_2)
                .child(
                    kit::status_banner(
                        "notes-damaged",
                        a.label(
                            "这篇笔记的原文件损坏或不见了，没有覆盖它。你写的内容还在这里。",
                            "The original file of this note is damaged or missing and was left alone. Your text is still here.",
                        ),
                        BannerTone::Danger,
                        t,
                    )
                    .flex_1()
                    .min_w_0(),
                )
                .child(
                    Button::secondary(name, a.label("另存为副本", "Save as a copy"), t)
                        .accessibility_id(name)
                        .focus_handle(&focus(window, name, cx))
                        .disabled(!tab.progress.idle())
                        .on_activate(cx, move |v, _, cx| v.save_copy(id, cx)),
                )
                .child(
                    Button::secondary(
                        retire,
                        a.label("另存副本并移除损坏记录", "Save copy & retire damaged"),
                        t,
                    )
                    .accessibility_id(retire)
                    .focus_handle(&focus(window, retire, cx))
                    .disabled(!tab.progress.idle())
                    .on_activate(cx, move |v, _, cx| v.save_copy_and_retire(id, cx)),
                ),
        )
    }

    /// The insert buttons, and beside them how the note stands.
    pub(super) fn render_foot(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let a = self.appearance;
        let (t, tab) = (a.tokens(), self.active()?);
        let state = if tab.progress.failed() {
            Some((a.label("保存失败", "Not saved"), true))
        } else {
            tab.progress
                .dirty()
                .then(|| (a.label("未保存", "Unsaved"), false))
        };
        let words = (!self.docked).then(|| {
            format!(
                "{}{}",
                grouped(tab.reading.words),
                a.label(" 字", " characters")
            )
        });
        let follows = self.media.as_ref().filter(|_| !self.docked).map(|media| {
            let name = follows(&home::title(Path::new(&media.title)), a);
            match self.position {
                Some(at) => format!("{name} · {}", clock(at)),
                None => name.to_string(),
            }
        });
        let buttons = self.insert_buttons(window, cx);
        if buttons.is_empty() && self.docked && state.is_none() {
            return None;
        }
        let about = follows
            .into_iter()
            .chain(words)
            .collect::<Vec<_>>()
            .join(" · ");
        Some(
            hrow()
                .flex_none()
                .w_full()
                .justify_center()
                .px(px(PAD))
                .pt(px(12.))
                .pb(px(16.))
                .child(
                    hrow()
                        .w_full()
                        .when(!self.docked, |v| {
                            v.max_w(px(MEASURE * f32::from(t.text_md) / 13.))
                        })
                        .gap(px(12.))
                        .child(
                            hrow()
                                .flex_initial()
                                .min_w_0()
                                .flex_wrap()
                                .gap(px(8.))
                                .children(buttons),
                        )
                        .child(
                            hrow()
                                .flex_1()
                                .min_w_0()
                                .justify_end()
                                .gap(t.sp_2)
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .child(kit::ellipsis_text(about))
                                .children(state.map(|(text, failed)| {
                                    div()
                                        .id("notes-state")
                                        .accessibility_id("notes-state")
                                        .flex_none()
                                        .when(failed, |v| v.text_color(t.danger))
                                        .child(text)
                                })),
                        ),
                ),
        )
    }
}

fn banner_strip(t: ThemeTokens) -> Div {
    div().flex_none().w_full().px(px(PAD)).py(t.sp_2)
}
