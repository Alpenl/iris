use super::{
    Appearance, ColorLabel, Context, Desktop, Edit, MarkSnapshot, State, Window, foreground,
};
use crate::ui::controls::command_button;
use gpui::{
    AnyElement, FocusHandle, KeyDownEvent, Role, WeakFocusHandle, div, prelude::*, px, relative,
    rgb, rgba,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Close,
    Change(Edit),
}

fn color_name(a: Appearance, color: Option<ColorLabel>) -> &'static str {
    use ColorLabel::*;
    match color {
        None => a.label("无色标", "No label"),
        Some(Red) => a.label("红色", "Red"),
        Some(Orange) => a.label("橙色", "Orange"),
        Some(Yellow) => a.label("黄色", "Yellow"),
        Some(Green) => a.label("绿色", "Green"),
        Some(Blue) => a.label("蓝色", "Blue"),
        Some(Purple) => a.label("紫色", "Purple"),
        Some(Gray) => a.label("灰色", "Gray"),
    }
}

impl Button {
    fn label(self, a: Appearance, rejected: bool) -> (String, String) {
        use Button::*;
        use Edit::*;
        let (id, zh, en) = match self {
            Close => ("marks-close", "关闭", "Close"),
            Change(Read) => ("marks-read", "重新读取", "Reload"),
            Change(Undo) => ("marks-undo", "撤销", "Undo"),
            Change(Redo) => ("marks-redo", "重做", "Redo"),
            Change(Reject) if rejected => ("marks-restore", "取消淘汰", "Clear rejection"),
            Change(Reject) => ("marks-reject", "标记淘汰", "Mark rejected"),
            Change(Rate(0)) => ("marks-unrate", "清除评分", "Clear rating"),
            Change(Rate(n)) => {
                let label = if a.english() {
                    if n == 1 {
                        "1 star".into()
                    } else {
                        format!("{n} stars")
                    }
                } else {
                    format!("{n} 星")
                };
                return (format!("marks-rate-{n}"), label);
            }
            Change(Color(None)) => ("marks-unlabel", "清除色标", "Clear label"),
            Change(Color(Some(color))) => {
                let name = color_name(a, Some(color));
                let label = if a.english() {
                    format!("{name} label")
                } else {
                    format!("{name}标记")
                };
                return (format!("marks-color-{}", color.as_str()), label);
            }
        };
        (id.into(), a.label(zh, en).into())
    }

    fn choices(busy: bool, ready: bool) -> Vec<Self> {
        use ColorLabel::*;
        use Edit::*;
        let mut buttons = vec![Self::Close];
        if !busy {
            buttons.push(Self::Change(Read));
            if ready {
                buttons.extend((1..=5).chain([0]).map(|n| Self::Change(Rate(n))));
                buttons.extend(
                    [Red, Orange, Yellow, Green, Blue, Purple, Gray]
                        .map(|c| Self::Change(Color(Some(c)))),
                );
                buttons.extend([Color(None), Reject, Undo, Redo].map(Self::Change));
            }
        }
        buttons
    }
}

pub(super) struct Editor {
    appearance: Appearance,
    prior: WeakFocusHandle,
    dialog: FocusHandle,
    controls: Vec<(Button, FocusHandle)>,
    status: &'static str,
    pub seen: Option<MarkSnapshot>,
}

impl Editor {
    pub fn new(view: &Desktop, window: &Window, cx: &mut Context<Desktop>) -> Self {
        Self {
            appearance: view.appearance,
            prior: window
                .focused(cx)
                .unwrap_or_else(|| view.focus.clone())
                .downgrade(),
            dialog: cx.focus_handle(),
            controls: Vec::new(),
            status: "",
            seen: None,
        }
    }

    fn mount(
        &mut self,
        busy: bool,
        preferred: Button,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.controls = Button::choices(busy, self.seen.is_some())
            .into_iter()
            .map(|b| (b, cx.focus_handle()))
            .collect();
        let focus = self
            .controls
            .iter()
            .find(|(b, _)| *b == preferred)
            .unwrap_or(&self.controls[0]);
        window.focus(&focus.1, cx);
        cx.notify();
    }

    pub fn wait(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.status = self
            .appearance
            .label("正在核对照片和标记…", "Checking the photo and its marks…");
        self.mount(true, Button::Close, window, cx);
    }

    pub fn interrupt(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        self.seen = None;
        self.status = self.appearance.label(
            "窗口已切换，请重新读取后核对结果。",
            "Window changed. Reload to check the result.",
        );
        self.mount(false, Button::Change(Edit::Read), window, cx);
    }

    pub fn finish(
        &mut self,
        edit: Edit,
        seen: Option<MarkSnapshot>,
        status: &'static str,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.seen = seen;
        self.status = status;
        let preferred = if seen.is_some() { edit } else { Edit::Read };
        self.mount(false, Button::Change(preferred), window, cx);
    }
}

impl Desktop {
    fn mark_button(&mut self, origin: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.study.marks.editor.as_ref() else {
            return;
        };
        let Some(&(action, _)) = editor.controls.iter().find(|(_, h)| h == origin) else {
            return;
        };
        if !foreground(window) {
            return;
        }
        if let Button::Change(edit) = action
            && self.photo_marks_current()
        {
            self.submit_marks(edit, window, cx);
        } else {
            let prior = editor.prior.upgrade().unwrap_or_else(|| self.focus.clone());
            let state = &mut self.study.marks;
            state.cancel();
            state.editor = None;
            state.watch = None;
            window.focus(&prior, cx);
            cx.notify();
        }
    }

    pub(in crate::ui::study) fn photo_marks_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.study.marks.editor.as_ref() else {
            return;
        };
        let key = &event.keystroke;
        let mods = key.modifiers;
        if !foreground(window) || mods.alt || mods.control || mods.platform {
            return;
        }
        let controls = &editor.controls;
        match key.key.as_str() {
            "escape" if !event.is_held => self.mark_button(&controls[0].1.clone(), window, cx),
            "tab" | "f6" => {
                let n = controls.len();
                let next = controls
                    .iter()
                    .position(|(_, h)| h.is_focused(window))
                    .map_or(0, |i| (i + if mods.shift { n - 1 } else { 1 }) % n);
                window.focus(&controls[next].1, cx);
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

impl State {
    pub(in crate::ui::study) fn render(&self, cx: &Context<Desktop>) -> Option<AnyElement> {
        let editor = self.editor.as_ref()?;
        let a = editor.appearance;
        let p = a.colors();
        let title = a.label("当前照片评分与色标", "Current photo rating and color label");
        let marks = editor.seen.map(MarkSnapshot::value);
        let rejected = marks.is_some_and(|m| m.rejected());
        let summary = marks.map(|m| {
            let label = color_name(a, m.color());
            let status = if rejected {
                a.label("已淘汰", "Rejected")
            } else {
                a.label("保留", "Kept")
            };
            let rating = if m.rating() == 0 {
                a.label("未评分", "Unrated").to_owned()
            } else if a.english() {
                format!("Rating {} / 5", m.rating())
            } else {
                format!("评分 {} / 5", m.rating())
            };
            format!("{rating} · {label} · {status}")
        });
        let mut card = div()
            .id(&editor.dialog)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .accessibility_id("marks-dialog")
            .aria_label(title)
            .w(relative(0.92))
            .max_w(px(550.))
            .max_h(relative(0.96))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgb(p.panel))
            .text_color(rgb(p.text))
            .text_size(px(a.metrics().text))
            .child(div().text_size(px(a.metrics().text + 4.)).child(title));
        if let Some(summary) = summary.as_ref() {
            card = card.child(
                div()
                    .id("marks-summary")
                    .role(Role::Document)
                    .accessibility_id("marks-summary")
                    .aria_label(summary.clone())
                    .child(summary.clone()),
            );
        }
        let mut row = div().flex().flex_wrap().gap(px(7.));
        for (button, handle) in &editor.controls {
            if matches!(
                button,
                Button::Change(Edit::Rate(1) | Edit::Color(Some(ColorLabel::Red)) | Edit::Reject)
            ) {
                card = card.child(row);
                row = div().flex().flex_wrap().gap(px(7.));
            }
            let (id, label) = button.label(a, rejected);
            let current = marks.is_some_and(|m| match button {
                Button::Change(Edit::Rate(n)) => *n != 0 && m.rating() == *n,
                Button::Change(Edit::Color(Some(c))) => m.color() == Some(*c),
                _ => false,
            });
            let origin = handle.clone();
            row = row.child(
                command_button(id, label.clone(), handle, cx, move |view, window, cx| {
                    view.mark_button(&origin, window, cx)
                })
                .border_1()
                .border_color(rgb(p.line))
                .px(px(9.))
                .py(px(6.))
                .rounded_md()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(p.hover)))
                .focus_visible(|s| s.border_color(rgb(p.accent)))
                .when(current, |v| {
                    v.bg(rgb(p.selected))
                        .aria_description(a.label("当前值", "Current"))
                })
                .child(label),
            );
        }
        let announcement = match summary {
            Some(current) => format!("{current} · {}", editor.status),
            None => editor.status.into(),
        };
        card = card.child(row).child(
            div()
                .id("marks-status")
                .role(Role::Status)
                .accessibility_id("marks-status")
                .aria_label(announcement)
                .text_color(rgb(p.muted))
                .child(editor.status),
        );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(p.scrim))
                .child(card)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Appearance, Button, Edit};
    use crate::ui::kit::Change;
    use std::collections::HashSet;

    #[test]
    fn stale_or_pending_review_has_no_write_controls() {
        use Button::{Change as Apply, Close};
        assert_eq!(Button::choices(true, true), [Close]);
        assert_eq!(Button::choices(true, false), [Close]);
        assert_eq!(Button::choices(false, false), [Close, Apply(Edit::Read)]);
        let controls = Button::choices(false, true);
        assert_eq!(controls.len(), 19);
        let zh = Appearance::default();
        let mut en = zh;
        assert!(en.apply(Change::Language));
        for rejected in [false, true] {
            let mut ids = HashSet::new();
            for button in &controls {
                let (id, cn) = button.label(zh, rejected);
                let (english_id, english) = button.label(en, rejected);
                assert_eq!(id, english_id);
                assert!(ids.insert(id));
                assert_ne!(cn, english);
            }
        }
        assert_ne!(
            Apply(Edit::Reject).label(zh, false),
            Apply(Edit::Reject).label(zh, true)
        );
    }
}
