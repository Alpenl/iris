//! Switching, recording, disabling and resetting all require an explicit
//! confirmation. Never apply the first row of a review on Return in search.
use super::{Bookmark, Desktop, Item, Page, bindings::review};
use crate::ui::kit::{
    self, Appearance, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize,
    command_button,
};
use gpui::{
    AnyElement, Context, FocusHandle, FontWeight, KeyDownEvent, Role, ScrollHandle, Window, div,
    prelude::*, px, relative,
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
    Review(Preview),
    FolderSkip(crate::ui::skip::Review),
    Resume(crate::progress::Resolution),
    Transfer(Transfer),
    ApplyingRepair(std::rc::Rc<()>),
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

fn edit_error(a: Appearance, error: Error) -> &'static str {
    match error {
        Error::Protected(_) => a.label(
            "该按键由系统或焦点导航保留，请换一个按键。",
            "The system or focus navigation reserves that key. Try another.",
        ),
        Error::TooMany => a.label(
            "备用按键已满，请先清除不需要的绑定。",
            "Remove a shortcut before adding another.",
        ),
        Error::Unavailable => a.label(
            "该按键或命令暂不可用，请换一个按键。",
            "This shortcut or command is unavailable. Try another key.",
        ),
        Error::Stale => a.label(
            "键位已变更，请重新预览。",
            "The shortcuts have changed. Review them again.",
        ),
        Error::Invalid | Error::Scoped => a.label(
            "无法使用该组合键，请重新录制。",
            "Invalid shortcut. Record another one.",
        ),
    }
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
                Intent::Review(_)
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
        let body = review(&self.keymap, &preview, self.appearance);
        self.present_prompt(
            self.appearance
                .label("预览快捷键更改", "Review shortcut changes"),
            body,
            Intent::Review(preview),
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
        if matches!(prompt.intent, Intent::ApplyingRepair(_)) {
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
        if commit && let Intent::Review(preview) = prompt.intent {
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
        if matches!(prompt.intent, Intent::ApplyingRepair(_)) {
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
                if !event.is_held {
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
        let make_button =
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
        let mode_badge = match &prompt.intent {
            Intent::Record { .. } => Some((a.label("录制中", "Recording"), BadgeTone::Accent)),
            Intent::Review(_) => {
                Some((a.label("快捷键预览", "Keymap preview"), BadgeTone::Neutral))
            }
            Intent::FolderSkip(_) => {
                Some((a.label("片头尾规则", "Folder skips"), BadgeTone::Neutral))
            }
            Intent::Resume(_) => Some((a.label("续播核对", "Resume check"), BadgeTone::Neutral)),
            Intent::Transfer(_) => Some((a.label("等待选择", "Waiting"), BadgeTone::Muted)),
            Intent::ApplyingRepair(_) => Some((a.label("执行中", "Applying"), BadgeTone::Accent)),
            Intent::Maintenance | Intent::MaintenanceAction(_) => None,
        };
        let hint = prompt.apply.is_some().then(|| match &prompt.intent {
            Intent::MaintenanceAction(_) => a.label(
                "上下键滚动，Tab 移至操作按钮，Esc 取消。",
                "Use ↑ or ↓ to scroll, Tab for actions, Esc to cancel.",
            ),
            Intent::Resume(_) => a.label(
                "Tab 移至确认按钮。同一资料中本片的续播位置会更新。",
                "Tab to Apply. This updates the resume position for this media in the current profile.",
            ),
            Intent::FolderSkip(_) => a.label(
                "上下键滚动，Tab 移至确认按钮。同一资料的普通窗口共用此规则。",
                "Use ↑ or ↓ to review. Tab to Apply. Regular windows share this rule.",
            ),
            _ => a.label(
                "上下键滚动，Tab 移至确认按钮。键位用于当前窗口，普通资料会保存手势。",
                "Use ↑ or ↓ to review. Tab to Apply. Keys are window-local. Regular profiles save gestures.",
            ),
        });
        let applying = matches!(prompt.intent, Intent::ApplyingRepair(_));
        let cancel_label = if matches!(prompt.intent, Intent::Maintenance) {
            a.label("返回", "Back")
        } else {
            a.label("取消", "Cancel")
        };
        let review_body: AnyElement = match &prompt.intent {
            Intent::Review(_) => {
                crate::ui::shortcuts::review_document_view(&prompt.body, t).into_any_element()
            }
            Intent::Record { .. } => div()
                .w_full()
                .min_h(px(120.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(t.sp_3)
                .py(px(16.))
                .child(
                    div()
                        .size(px((40. * t.ui_scale).round()))
                        .rounded(t.r_md)
                        .bg(t.accent_tint)
                        .border_1()
                        .border_color(t.accent)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(kit::icons::render(
                            Glyph::Command,
                            IconSize::Lg,
                            t.accent,
                            t,
                        )),
                )
                .child(
                    div()
                        .w_full()
                        .text_center()
                        .text_size(t.text_md)
                        .text_color(t.text)
                        .line_height(relative(1.5))
                        .child(prompt.body.clone()),
                )
                .child(
                    kit::hstack(8.)
                        .child(kit::keycap_hint("Tab", a.label("切换焦点", "Focus"), t))
                        .child(kit::keycap_hint("Esc", a.label("取消", "Cancel"), t)),
                )
                .into_any_element(),
            _ => div()
                .w_full()
                .text_size(t.text_sm)
                .text_color(t.text)
                .line_height(relative(1.55))
                .child(prompt.body.clone())
                .into_any_element(),
        };
        div()
            .id(&prompt.focus)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .w_full()
                    .flex_none()
                    .min_h(px((f32::from(t.control_h_md) + 12.).max(40.)))
                    .px(px(14.))
                    .py(t.sp_2)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(t.sp_2)
                    .bg(t.bg)
                    .border_b_1()
                    .border_color(t.line)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(t.sp_2)
                            .child(div().size(px(6.)).flex_none().bg(t.accent))
                            .child(
                                kit::ellipsis_text(prompt.title)
                                    .flex_1()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_size(t.text_lg)
                                    .text_color(t.text),
                            ),
                    )
                    .when_some(mode_badge, |d, (label, tone)| {
                        d.child(kit::badge(label, tone, t))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p(px(14.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .when_some(hint, |v, text| {
                        v.child(
                            div()
                                .flex_none()
                                .text_size(t.text_sm)
                                .text_color(t.text_dim)
                                .line_height(relative(1.4))
                                .child(text),
                        )
                    })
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
                            .flex_1()
                            .min_h_0()
                            .p(px(12.))
                            .rounded(t.r_md)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .focus_visible(move |s| s.border_color(t.accent))
                            .child(review_body),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .min_h(px(44.))
                    .flex_none()
                    .px(px(14.))
                    .py(t.sp_2)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(t.sp_2)
                    .bg(t.bg)
                    .border_t_1()
                    .border_color(t.line)
                    .child(
                        kit::hstack(8.)
                            .when(!applying, |d| {
                                d.child(kit::keycap_hint("Esc", cancel_label, t))
                            })
                            .when(prompt.apply.is_some(), |d| {
                                d.child(kit::keycap_hint("Tab", a.label("切换", "Next"), t))
                            }),
                    )
                    .child(
                        kit::hstack(8.)
                            .flex_none()
                            .when(!applying, |v| {
                                v.child(make_button(
                                    "palette-cancel",
                                    cancel_label,
                                    ButtonVariant::Secondary,
                                    &prompt.cancel,
                                ))
                            })
                            .when_some(prompt.apply.as_ref(), |v, focus| {
                                let apply_label = match &prompt.intent {
                                    Intent::MaintenanceAction(Some(choice)) => {
                                        choice.label(a.english())
                                    }
                                    _ => a.label("确认应用", "Apply"),
                                };
                                v.child(make_button(
                                    "palette-apply",
                                    apply_label,
                                    ButtonVariant::Primary,
                                    focus,
                                ))
                            }),
                    ),
            )
            .into_any_element()
    }
}
