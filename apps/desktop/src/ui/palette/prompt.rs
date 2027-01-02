//! Switching, recording, disabling and resetting all require an explicit
//! confirmation. Never apply the first row of a review on Return in search.
use super::{Bookmark, Desktop, Item, Page};
use crate::ui::kit::{self, Appearance, ButtonSize, ButtonStyle, ButtonVariant, command_button};
use crate::ui::shortcuts::Review;
use gpui::{
    AnyElement, Context, FocusHandle, FontWeight, KeyDownEvent, Role, ScrollHandle, Window, div,
    prelude::*, px, relative, rgba,
};
use iris_app::shortcuts::{Chord, Command, Content, Edit, Error, Preview};
use iris_base::rt::CancelToken;

pub(super) struct Transfer(pub(super) CancelToken);

impl Drop for Transfer {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) enum Intent {
    Record {
        command: Command,
        scope: Content,
        add: bool,
    },
    Review(Preview, Review),
    FolderSkip(crate::ui::skip::Review),
    Resume(crate::progress::Resolution),
    Transfer(Transfer),
    ApplyingMaintenance {
        ticket: std::rc::Rc<()>,
        _cancel: Option<Transfer>,
    },
    Maintenance,
    MaintenanceAction(Option<Box<super::maintenance::Choice>>),
}

pub(super) struct Prompt {
    pub title: &'static str,
    pub intent: Intent,
    source: Bookmark,
    body: String,
    focus: FocusHandle,
    cancel: FocusHandle,
    apply: Option<FocusHandle>,
    scroll: ScrollHandle,
}

fn is_bare_modifier(key: &str) -> bool {
    matches!(
        key,
        "shift" | "control" | "alt" | "platform" | "super" | "meta" | "fn"
    )
}

fn edit_error(a: Appearance, error: Error) -> &'static str {
    let (zh, en) = match error {
        Error::Protected(_) => (
            "该按键由系统或焦点导航保留，请换一个按键。",
            "The system or focus navigation reserves that key. Try another.",
        ),
        Error::TooMany => (
            "备用按键已满，请先清除不需要的绑定。",
            "Remove a shortcut before adding another.",
        ),
        Error::Unavailable => (
            "该按键或命令暂不可用，请换一个按键。",
            "This shortcut or command is unavailable. Try another key.",
        ),
        Error::Stale => (
            "键位已变更，请重新预览。",
            "The shortcuts have changed. Review them again.",
        ),
        Error::Invalid | Error::Scoped => (
            "无法使用该组合键，请重新录制。",
            "Invalid shortcut. Record another one.",
        ),
    };
    a.label(zh, en)
}

impl Desktop {
    pub(super) fn present_prompt(
        &mut self,
        title: &'static str,
        body: String,
        intent: Intent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.palette.as_mut() else {
            return;
        };
        let source = panel
            .prompt
            .take()
            .map(|old| old.source)
            .unwrap_or_else(|| panel.location(window));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        panel.prompt = Some(Prompt {
            title,
            body,
            focus,
            cancel: cx.focus_handle(),
            source,
            apply: matches!(
                intent,
                Intent::Review(..)
                    | Intent::FolderSkip(_)
                    | Intent::Resume(_)
                    | Intent::MaintenanceAction(Some(_))
            )
            .then(|| cx.focus_handle()),
            intent,
            scroll: ScrollHandle::new(),
        });
        cx.notify();
    }

    pub(super) fn review_keymap(
        &mut self,
        preview: Preview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let a = self.appearance;
        let review = Review::new(&self.keymap, &preview, None, a);
        self.present_prompt(
            a.label("预览快捷键更改", "Review shortcut changes"),
            review.text(a),
            Intent::Review(preview, review),
            window,
            cx,
        );
    }

    pub(super) fn edit_keymap(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.as_ref() else {
            return;
        };
        let change = match (item, panel.page) {
            (Item::Scheme(scheme), Page::Schemes) => Ok(self.keymap.switch(scheme)),
            (Item::AssignGesture(action), Page::Gesture(scope, gesture)) => {
                self.keymap.edit_gesture(scope, gesture, action)
            }
            (Item::Record { add }, Page::Editor(scope, command)) => {
                return self.present_prompt(
                    self.appearance.label("录制快捷键", "Record shortcut"),
                    if self.appearance.english() {
                        format!(
                            "Press the shortcut for {}. Tab and F6 move focus. Escape cancels.",
                            command.en()
                        )
                    } else {
                        format!(
                            "按下要用于「{}」的组合键。Tab 和 F6 用于切换焦点，Esc 取消。",
                            command.zh()
                        )
                    },
                    Intent::Record {
                        command,
                        scope,
                        add,
                    },
                    window,
                    cx,
                );
            }
            (Item::Reset, Page::Editor(scope, command)) => {
                self.keymap.edit(command, scope, Edit::Reset)
            }
            (Item::Disable, Page::Editor(scope, command)) => {
                self.keymap.edit(command, scope, Edit::Disable)
            }
            _ => return,
        };
        match change {
            Ok(proposal) => self.review_keymap(proposal, window, cx),
            Err(error) => {
                if let Some(panel) = self.palette.as_mut() {
                    panel.status = Some(edit_error(self.appearance, error));
                }
                cx.notify();
            }
        }
    }

    fn prompt_action(&mut self, origin: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prompt) = self
            .palette
            .as_ref()
            .and_then(|panel| panel.prompt.as_ref())
        else {
            return;
        };
        if matches!(prompt.intent, Intent::ApplyingMaintenance { .. }) {
            return;
        }
        let commit = prompt.apply.as_ref() == Some(origin);
        if commit
            && matches!(
                prompt.intent,
                Intent::FolderSkip(_) | Intent::Resume(_) | Intent::MaintenanceAction(_)
            )
            && !window.is_window_active()
        {
            return;
        }
        if !commit && prompt.cancel != *origin {
            return;
        }
        if !self.verify_palette(window, cx) {
            return;
        }
        if commit
            && let Some(Intent::MaintenanceAction(choice)) = self
                .palette
                .as_mut()
                .and_then(|panel| panel.prompt.as_mut())
                .map(|prompt| &mut prompt.intent)
        {
            if let Some(choice) = choice.take() {
                self.apply_maintenance(*choice, window, cx);
            }
            return;
        }
        self.end_prompt(commit, None, window, cx);
    }

    pub(super) fn end_prompt(
        &mut self,
        commit: bool,
        mut status: Option<&'static str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(prompt) = self.palette.as_mut().and_then(|panel| panel.prompt.take()) else {
            return;
        };
        if commit && let Intent::Resume(review) = prompt.intent {
            self.dismiss_palette(window, cx);
            self.apply_resume(review, cx);
            return;
        }
        if commit && let Intent::FolderSkip(review) = prompt.intent {
            self.dismiss_palette(window, cx);
            self.apply_folder(review, cx);
            return;
        }
        if commit && let Intent::Review(preview, _) = prompt.intent {
            let gestures = preview.gesture_changes().to_vec();
            status = Some(match self.keymap.confirm(preview) {
                Ok(()) => {
                    self.shortcut_keys.clear();
                    if !gestures.is_empty()
                        && let Some(controls) = &self.device_controls
                    {
                        if controls.gestures(&gestures) {
                            self.appearance.label(
                                "已应用。普通窗口退出时保存手势。",
                                "Applied. Gestures will be saved on normal exit.",
                            )
                        } else {
                            self.appearance.label(
                                "其他窗口已更改手势。本次只用于当前窗口。",
                                "Gestures changed in another window. Applied here only.",
                            )
                        }
                    } else {
                        self.appearance
                            .label("已应用到当前窗口。", "Applied to this window.")
                    }
                }
                Err(error) => edit_error(self.appearance, error),
            });
        }
        if let Some(panel) = self.palette.take() {
            self.mount_palette(panel.nav, prompt.source, window, cx);
        }
        if let Some(panel) = self.palette.as_mut() {
            panel.status = status;
        }
        cx.notify();
    }

    pub(super) fn prompt_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.verify_palette(window, cx) {
            return;
        }
        let Some(prompt) = self
            .palette
            .as_ref()
            .and_then(|panel| panel.prompt.as_ref())
        else {
            return;
        };
        if matches!(prompt.intent, Intent::ApplyingMaintenance { .. }) {
            cx.stop_propagation();
            return;
        }
        let key = &event.keystroke;
        let m = key.modifiers;
        let plain = !m.platform && !m.control && !m.alt;
        match key.key.as_str() {
            "escape" if plain && !event.is_held => {
                self.prompt_action(&prompt.cancel.clone(), window, cx)
            }
            "tab" | "f6" if plain => {
                let mut stops = vec![&prompt.focus, &prompt.cancel];
                stops.extend(prompt.apply.as_ref());
                let here = stops
                    .iter()
                    .position(|focus| focus.is_focused(window))
                    .unwrap_or(0);
                let delta = if m.shift { stops.len() - 1 } else { 1 };
                window.focus(stops[(here + delta) % stops.len()], cx);
            }
            _ if !prompt.focus.is_focused(window) => return,
            _ if let Intent::Record {
                command,
                scope,
                add,
            } = prompt.intent =>
            {
                if !event.is_held && !is_bare_modifier(&key.key) {
                    let proposal =
                        Chord::from_parts(&key.key, m.platform, m.control, m.alt, m.shift)
                            .and_then(|key| {
                                let name = key.portable(self.keymap.host());
                                self.keymap.edit(
                                    command,
                                    scope,
                                    if add {
                                        Edit::Add(&name)
                                    } else {
                                        Edit::Replace(&name)
                                    },
                                )
                            });
                    match proposal {
                        Ok(preview) => self.review_keymap(preview, window, cx),
                        Err(error) => {
                            if let Some(prompt) =
                                self.palette.as_mut().and_then(|p| p.prompt.as_mut())
                            {
                                prompt.body = edit_error(self.appearance, error).into();
                            }
                            cx.notify();
                        }
                    }
                }
            }
            name => {
                let mut offset = prompt.scroll.offset();
                match name {
                    "up" => offset.y += px(20.),
                    "down" => offset.y -= px(20.),
                    "pageup" => offset.y += px(120.),
                    "pagedown" => offset.y -= px(120.),
                    "home" => offset.y = px(0.),
                    "end" => offset.y = -prompt.scroll.max_offset().y,
                    _ => return,
                }
                prompt.scroll.set_offset(offset);
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn prompt_content(&self, prompt: &Prompt, cx: &Context<Self>) -> AnyElement {
        let a = self.appearance;
        let t = a.tokens();
        let button =
            |id: &'static str, label: &'static str, variant: ButtonVariant, focus: &FocusHandle| {
                let origin = focus.clone();
                kit::style_button(
                    command_button(id, label, focus, cx, move |view, window, cx| {
                        view.prompt_action(&origin, window, cx)
                    }),
                    ButtonStyle::new(variant, ButtonSize::Md),
                    t,
                )
                .child(label)
            };
        let note = match &prompt.intent {
            Intent::Review(..) => Some(a.label(
                "键位用于当前窗口，普通资料会保存手势。",
                "Keys are window-local. Regular profiles save gestures.",
            )),
            Intent::FolderSkip(_) => Some(a.label(
                "同一资料的普通窗口共用此规则。",
                "Regular windows share this rule.",
            )),
            Intent::Resume(_) => Some(a.label(
                "同一资料中本片的续播位置会更新。",
                "This updates the resume position for this media in the current profile.",
            )),
            _ => None,
        };
        let text = || {
            div()
                .w_full()
                .text_size(t.text_md)
                .line_height(relative(1.55))
                .child(prompt.body.clone())
        };
        let body = match &prompt.intent {
            Intent::Review(_, review) => review.view(a),
            // The next key press is the answer, so its request takes the stage.
            Intent::Record { .. } => text().px(px(40.)).py(px(28.)).text_center(),
            _ => text(),
        };
        let applying = matches!(prompt.intent, Intent::ApplyingMaintenance { .. });
        // Reading text needs a frame only under keyboard focus. It sits outside
        // the text, which stays aligned with the title. Recording keeps focus
        // all the time, so there the frame itself lines up.
        let recording = matches!(prompt.intent, Intent::Record { .. });
        div()
            .id(&prompt.focus)
            .flex_shrink_1()
            .min_h_0()
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(
                kit::vstack(6.)
                    .flex_none()
                    .child(
                        kit::ellipsis_text(prompt.title)
                            .w_full()
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_lg),
                    )
                    .children(note.map(|note| {
                        div()
                            .w_full()
                            .text_size(t.text_sm)
                            .line_height(relative(1.5))
                            .text_color(t.text_dim)
                            .child(note)
                    })),
            )
            .child(
                div()
                    .id("palette-review")
                    .accessibility_id("palette-review")
                    .role(Role::Document)
                    .aria_label(prompt.title)
                    .aria_value(prompt.body.clone())
                    .track_focus(&prompt.focus)
                    .track_scroll(&prompt.scroll)
                    .overflow_y_scroll()
                    .flex_shrink_1()
                    .min_h_0()
                    .when(!recording, |v| v.mx(px(-9.)))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(t.r_sm)
                    .border_1()
                    .border_color(rgba(0))
                    .focus_visible(move |s| s.border_color(t.line_strong))
                    .child(body),
            )
            .when(!applying, |v| {
                let cancel = if matches!(prompt.intent, Intent::Maintenance) {
                    a.label("返回", "Back")
                } else {
                    a.label("取消", "Cancel")
                };
                v.child(
                    kit::hstack(8.)
                        .flex_none()
                        .justify_end()
                        .child(button(
                            "palette-cancel",
                            cancel,
                            ButtonVariant::Secondary,
                            &prompt.cancel,
                        ))
                        .children(prompt.apply.as_ref().map(|focus| {
                            let apply = match &prompt.intent {
                                Intent::MaintenanceAction(Some(choice)) => {
                                    choice.label(a.english())
                                }
                                _ => a.label("确认应用", "Apply"),
                            };
                            button("palette-apply", apply, ButtonVariant::Primary, focus)
                        })),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_modifier_keydowns_are_ignored_while_recording_chords() {
        for modifier in ["shift", "control", "alt", "platform", "super", "meta", "fn"] {
            assert!(is_bare_modifier(modifier), "{modifier}");
        }
        for actual_key in ["k", "space", "f1", "escape", "tab"] {
            assert!(!is_bare_modifier(actual_key), "{actual_key}");
        }
        assert!(edit_error(Appearance::default(), Error::Invalid).contains("重新录制"));
        assert!(
            edit_error(Appearance::default().with_english(true), Error::Invalid)
                .contains("Record another")
        );
    }
}
