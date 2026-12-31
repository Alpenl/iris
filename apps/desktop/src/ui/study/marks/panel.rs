use super::{
    Appearance, ColorLabel, Context, Desktop, Edit, MarkSnapshot, State, Window, foreground,
};
use crate::ui::{
    controls::command_button,
    kit::{
        BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
        color_dot, hstack, icons, modal_backdrop, modal_card, modal_footer, modal_header,
        status_banner, style_button, style_icon_button, tooltip_view,
    },
};
use gpui::{
    AnyElement, FocusHandle, KeyDownEvent, Rgba, Role, WeakFocusHandle, div, prelude::*, px, rgb,
};

// Calibrated theme-independent color-label swatches matching main (`annotations.rs`).
const fn color_swatch_hex(label: ColorLabel) -> u32 {
    match label {
        ColorLabel::Red => 0xE75654,
        ColorLabel::Orange => 0xEF913A,
        ColorLabel::Yellow => 0xE7BE43,
        ColorLabel::Green => 0x48B683,
        ColorLabel::Blue => 0x528DEA,
        ColorLabel::Purple => 0xA079D7,
        ColorLabel::Gray => 0x94979E,
    }
}

fn star_color(t: ThemeTokens) -> Rgba {
    if t.is_light { t.accent } else { rgb(0xFFCF67) }
}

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

    fn place(self) -> Place {
        match self {
            Self::Change(Edit::Rate(_)) => Place::Rating,
            Self::Change(Edit::Color(_)) => Place::Color,
            Self::Change(Edit::Undo | Edit::Redo) => Place::Aside,
            Self::Change(Edit::Reject) => Place::Answer,
            Self::Change(Edit::Read) | Self::Close => Place::Header,
        }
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

/// Where a button sits in the dialog, in reading order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Place {
    Rating,
    Color,
    Aside,
    Answer,
    Header,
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
        let mut choices = Button::choices(busy, self.seen.is_some());
        // Close stays last, after the button beside it.
        choices.sort_by_key(|b| (b.place(), *b == Button::Close));
        self.controls = choices
            .into_iter()
            .map(|b| (b, cx.focus_handle()))
            .collect();
        if let Some(focus) = self.find(preferred).or_else(|| self.find(Button::Close)) {
            window.focus(focus, cx);
        }
        cx.notify();
    }

    fn find(&self, button: Button) -> Option<&FocusHandle> {
        self.controls
            .iter()
            .find_map(|(b, focus)| (*b == button).then_some(focus))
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
            "escape" if !event.is_held => {
                if let Some(close) = editor.find(Button::Close).cloned() {
                    self.mark_button(&close, window, cx);
                }
            }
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
        let t = a.tokens();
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

        let (mut stars, mut colors, mut aside, mut answers, mut top) =
            (vec![], vec![], vec![], vec![], vec![]);
        for (button, handle) in &editor.controls {
            let (id, label) = button.label(a, rejected);
            let current = marks.is_some_and(|m| match button {
                Button::Change(Edit::Rate(n)) => *n != 0 && m.rating() == *n,
                Button::Change(Edit::Color(Some(c))) => m.color() == Some(*c),
                _ => false,
            });
            let origin = handle.clone();
            let base = command_button(id, label.clone(), handle, cx, move |view, window, cx| {
                view.mark_button(&origin, window, cx)
            })
            .when(current, |v| {
                v.aria_description(a.label("当前值", "Current"))
            });
            let quiet = |size| ButtonStyle::new(ButtonVariant::Ghost, size);
            let square = |el, content: AnyElement| {
                style_button(el, quiet(ButtonSize::Sm), t)
                    .w(t.control_h_sm)
                    .px_0()
                    .child(content)
            };
            match button {
                Button::Close => {
                    top.push(style_icon_button(
                        base,
                        Glyph::Close,
                        false,
                        false,
                        false,
                        t,
                    ));
                }
                Button::Change(Edit::Read) => {
                    top.push(style_button(base, quiet(ButtonSize::Md), t).child(label));
                }
                Button::Change(Edit::Rate(n)) if *n != 0 => {
                    let filled = marks.is_some_and(|m| *n <= m.rating());
                    let (glyph, ink) = if filled {
                        (Glyph::StarFill, star_color(t))
                    } else {
                        (Glyph::Star, t.text_dim)
                    };
                    let star = icons::render(glyph, IconSize::Md, ink, t).into_any_element();
                    stars.push(square(base, star));
                }
                Button::Change(Edit::Color(Some(c))) => {
                    let dot = color_dot(color_swatch_hex(*c), 12., t).into_any_element();
                    colors.push(
                        square(base, dot)
                            .when(current, |v| v.bg(t.selected))
                            .tooltip(tooltip_view(t, label, None)),
                    );
                }
                Button::Change(Edit::Rate(_)) => {
                    stars.push(
                        style_button(base, quiet(ButtonSize::Sm), t)
                            .ml_auto()
                            .child(label),
                    );
                }
                Button::Change(Edit::Color(None)) => {
                    colors.push(
                        style_button(base, quiet(ButtonSize::Sm), t)
                            .ml_auto()
                            .child(label),
                    );
                }
                Button::Change(Edit::Undo | Edit::Redo) => {
                    aside.push(style_button(base, quiet(ButtonSize::Md), t).child(label));
                }
                // A rejection only marks the photo and can be cleared again.
                Button::Change(Edit::Reject) => answers.push(
                    style_button(
                        base,
                        ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md),
                        t,
                    )
                    .child(label),
                ),
            }
        }

        let empty = summary.is_none();
        let row = |name: &'static str| {
            hstack(4.).w_full().flex_wrap().mr(px(-7.)).child(
                div()
                    .flex_none()
                    .w(px((56. * t.ui_scale).round()))
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(name),
            )
        };
        let body = summary.clone().map(|text| {
            div()
                .id("marks-body")
                .w_full()
                .flex_shrink_1()
                .min_h_0()
                .overflow_y_scroll()
                .p(px(16.))
                .flex()
                .flex_col()
                .gap(t.sp_2)
                .child(
                    div()
                        .id("marks-summary")
                        .role(Role::Document)
                        .accessibility_id("marks-summary")
                        .aria_label(text.clone())
                        .w_full()
                        .pb(t.sp_1)
                        .child(text),
                )
                .child(row(a.label("评分", "Rating")).children(stars))
                .child(row(a.label("色标", "Label")).children(colors))
        });
        let announcement = match summary {
            Some(current) => format!("{current} · {}", editor.status),
            None => editor.status.into(),
        };
        let status = div()
            .w_full()
            .flex_none()
            .px(px(16.))
            .pb(px(12.))
            .when(empty, |v| v.pt(px(16.)))
            .child(
                status_banner(
                    "marks-status",
                    editor.status,
                    if empty {
                        BannerTone::Accent
                    } else {
                        BannerTone::Info
                    },
                    t,
                )
                .aria_label(announcement),
            );
        let top = hstack(4.).flex_none().children(top).into_any_element();
        let scale = t.ui_scale.max(1.);
        let card = modal_card(
            &editor.dialog,
            title,
            (480. * scale).round(),
            (560. * scale).round(),
            false,
            t,
        )
        .accessibility_id("marks-dialog")
        .font_family(a.font())
        .text_size(t.text_md)
        .text_color(t.text)
        .child(modal_header(None, title, None, Some(top), t))
        .children(body)
        .child(status)
        .when(!answers.is_empty(), |v| {
            v.child(
                modal_footer(t)
                    .child(hstack(4.).ml(px(-7.)).mr_auto().children(aside))
                    .children(answers),
            )
        });
        Some(
            modal_backdrop("marks-backdrop", px(0.), t)
                .on_pinch(|_, _, cx| cx.stop_propagation())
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
