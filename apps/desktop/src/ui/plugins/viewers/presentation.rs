//! Rebuild native controls for each new target. Retained accessibility
//! actions cannot select a different plugin after navigation.
use super::{
    Action, CHANGED, Desktop, Picker,
    reading::{self, Control},
};
use crate::ui::kit::{
    Appearance, BadgeTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize, ThemeTokens,
    badge, command_button, ellipsis_text, hbetween, hstack, icons, inset_card, modal_backdrop,
    style_button, vstack,
};
use gpui::{
    AnyElement, Context, Div, FontWeight, HighlightStyle, KeyDownEvent, MouseButton, Role,
    ScrollHandle, StyledText, Window, div, prelude::*, px, relative,
};
use iris_base::text::hex_encode;
use iris_plugin_host::{
    manifest::ViewerSurface,
    runner::{CHUNK_LIMIT, VIEWER_MAX_BYTES, VIEWER_MAX_READS, ViewerResult},
};
use std::rc::Rc;

impl Action {
    fn label(self, active: bool, a: Appearance, remembered: bool) -> (&'static str, &'static str) {
        match self {
            Self::Back if active => ("viewer-return", "撤销并返回"),
            Self::Back => ("viewer-return", "返回原列表"),
            Self::Previous => ("viewer-previous", "上一个"),
            Self::Next => ("viewer-next", "下一个"),
            Self::Check => ("viewer-check", "核对此候选"),
            Self::Open => ("viewer-open", "允许读取此文件并打开"),
            Self::PreviousPage => ("viewer-page-previous", "允许读取上一页"),
            Self::NextPage => ("viewer-page-next", "允许读取下一页"),
            Self::LocatePage => ("viewer-page-locate", "定位到书签页"),
            Self::Read(control) => control.label(a, remembered),
        }
    }
}

impl Picker {
    fn showing_page(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.page.is_some())
    }

    fn actions(&self) -> Vec<Action> {
        let mut actions = vec![Action::Back];
        if let Some(active) = &self.active {
            if let Some(page) = active.page.as_ref()
                && !self.reading.busy
            {
                if self.reading.find_field().is_some() {
                    self.reading.actions(&mut actions, false);
                    actions.rotate_left(1);
                    return actions;
                }
                actions.extend(
                    [Action::PreviousPage, Action::NextPage]
                        .into_iter()
                        .filter(|action| action.locator(Some(page)).is_ok()),
                );
                let local = self
                    .candidates
                    .as_ref()
                    .is_some_and(|list| list.selection.local().is_some());
                self.reading.actions(&mut actions, local);
            }
        } else if let Some(list) = &self.candidates
            && !list.checking
        {
            if list.offers.len() > 1 {
                actions.extend([Action::Previous, Action::Next]);
            }
            if !list.checked {
                actions.push(Action::Check);
            } else if list.offers[list.row].viewer().is_some() {
                actions.push(Action::Open);
            }
        }
        actions
    }

    // Completing an optional bookmark lookup is not page navigation.
    // Preserve the document, scroll offset and existing button focus.
    pub(super) fn refresh_reading(&mut self, cx: &mut Context<Desktop>) {
        let controls = self
            .actions()
            .into_iter()
            .map(|action| {
                let focus = self
                    .controls
                    .iter()
                    .find(|(prior, _)| *prior == action)
                    .map_or_else(|| cx.focus_handle(), |(_, focus)| focus.clone());
                (action, focus)
            })
            .collect();
        self.controls = Rc::new(controls);
        cx.notify();
    }

    pub(super) fn mount(&mut self, focus: Action, window: &mut Window, cx: &mut Context<Desktop>) {
        self.scroll = ScrollHandle::new();
        self.refocus(focus, window, cx);
    }

    pub(super) fn refocus(
        &mut self,
        focus: Action,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.controls = Rc::new(
            self.actions()
                .into_iter()
                .map(|action| (action, cx.focus_handle()))
                .collect(),
        );
        if let Some(field) = self.reading.find_field() {
            let target = field.read(cx).focus.clone();
            window.focus(&target, cx);
            cx.notify();
            return;
        }
        let selected = self
            .controls
            .iter()
            .find(|(a, _)| *a == focus)
            .unwrap_or(&self.controls[0]);
        window.focus(
            if self.showing_page() && !(matches!(focus, Action::Read(_)) && selected.0 == focus) {
                &self.document
            } else {
                &selected.1
            },
            cx,
        );
        cx.notify();
    }

    fn verification_card(
        &self,
        host: &Desktop,
        fallback: &str,
        t: ThemeTokens,
        cx: &Context<Desktop>,
    ) -> Div {
        let Some(list) = &self.candidates else {
            let is_error = self.notice.contains("没有")
                || self.notice.contains("无法")
                || self.notice.contains("变化");
            return inset_card(6., t)
                .border_color(if is_error { t.danger } else { t.line })
                .bg(if is_error { t.danger_tint } else { t.bg })
                .child(
                    hstack(8.)
                        .child(div().flex_none().size(px(6.)).bg(if is_error {
                            t.danger
                        } else {
                            t.accent
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_sm)
                                .text_color(if is_error { t.danger } else { t.text })
                                .child(fallback.to_owned()),
                        ),
                );
        };
        if !host.viewer_current(self, cx) {
            return inset_card(6., t)
                .border_color(t.danger)
                .bg(t.danger_tint)
                .child(
                    hstack(8.)
                        .child(div().flex_none().size(px(6.)).bg(t.danger))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_sm)
                                .text_color(t.danger)
                                .child(CHANGED),
                        ),
                );
        }
        if list.checking {
            return inset_card(6., t)
                .border_color(t.accent)
                .bg(t.accent_tint)
                .child(
                    hstack(8.)
                        .child(div().flex_none().size(px(6.)).bg(t.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_sm)
                                .text_color(t.text)
                                .child("正在复核所选插件的安装记录和包摘要…"),
                        ),
                );
        }
        if self.active.is_some() {
            return inset_card(6., t)
                .border_color(t.accent)
                .bg(t.accent_tint)
                .child(
                    hstack(8.)
                        .child(div().flex_none().size(px(6.)).bg(t.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(t.text_sm)
                                .text_color(t.text)
                                .child("正在核验所选文件并请求本页内容…"),
                        ),
                );
        }
        let Some((_, selected, _)) = list.current(host.plugin_center.read(cx), self.target.profile)
        else {
            return inset_card(6., t)
                .border_color(t.danger)
                .bg(t.danger_tint)
                .child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.danger)
                        .child(CHANGED),
                );
        };
        let offer = &list.offers[list.row];
        let surface = match offer.surface() {
            Some(ViewerSurface::Sidebar) => "侧栏",
            Some(ViewerSurface::Dock) => "停靠面板",
            Some(ViewerSurface::Modal) => "对话框",
            None => "单文件查看器（实验）",
        };
        let can_open = offer.viewer().is_some();

        let identity_card = inset_card(8., t)
            .border_color(if list.checked { t.accent } else { t.line })
            .child(
                hbetween(8.)
                    .w_full()
                    .flex_wrap()
                    .gap_y(px(4.))
                    .child(
                        hstack(8.)
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .size(px(28.))
                                    .flex_none()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(t.r_sm)
                                    .bg(t.surface)
                                    .border_1()
                                    .border_color(if list.checked { t.accent } else { t.line })
                                    .child(icons::render(
                                        Glyph::FilePath,
                                        IconSize::Sm,
                                        if list.checked { t.accent } else { t.text_dim },
                                        t,
                                    )),
                            )
                            .child(
                                vstack(2.)
                                    .flex_1()
                                    .min_w_0()
                                    .child(
                                        hstack(6.)
                                            .w_full()
                                            .child(
                                                ellipsis_text(selected.id().to_owned())
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_size(t.text_md)
                                                    .text_color(t.text),
                                            )
                                            .child(badge(
                                                format!("v{}", selected.version()),
                                                BadgeTone::Neutral,
                                                t,
                                            )),
                                    )
                                    .child(
                                        ellipsis_text(list.selection.description())
                                            .text_size(t.text_xs)
                                            .text_color(t.text_dim),
                                    ),
                            ),
                    )
                    .child(
                        hstack(4.)
                            .flex_none()
                            .child(badge(
                                format!("候选 {} / {}", list.row + 1, list.offers.len()),
                                BadgeTone::Neutral,
                                t,
                            ))
                            .child(badge(surface, BadgeTone::Muted, t)),
                    ),
            );

        let mut cards = vstack(8.).w_full().child(identity_card);

        if list.checked {
            let hash = hex_encode(&selected.sha256());
            let grouped = hash
                .as_bytes()
                .chunks(16)
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ");
            let mut verify_card = inset_card(6., t)
                .child(
                    hbetween(6.)
                        .w_full()
                        .flex_wrap()
                        .child(
                            hstack(6.)
                                .child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                                .child(
                                    div()
                                        .text_size(t.text_sm)
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(t.text)
                                        .child("已核对安装包"),
                                ),
                        )
                        .child(badge(
                            selected.source().repository.clone(),
                            BadgeTone::Neutral,
                            t,
                        )),
                )
                .child(
                    hstack(6.)
                        .w_full()
                        .items_start()
                        .child(
                            div()
                                .flex_none()
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .child("SHA-256"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(t.font_mono)
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .child(grouped),
                        ),
                );

            if let Some(spec) = offer.viewer() {
                let check = if spec.prefix_len() == 0 {
                    "扩展名符合声明，实际内容仍需查看器确认。"
                } else {
                    "授权后，应用会先核对文件开头是否符合声明。"
                };
                verify_card = verify_card
                    .child(
                        div()
                            .pt(px(4.))
                            .border_t_1()
                            .border_color(t.line)
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .child(badge("单文件只读", BadgeTone::Accent, t))
                            .child(badge(
                                format!("≤ {VIEWER_MAX_READS} 块"),
                                BadgeTone::Neutral,
                                t,
                            ))
                            .child(badge(
                                format!("≤ {} MiB/块", CHUNK_LIMIT / 1_048_576),
                                BadgeTone::Neutral,
                                t,
                            ))
                            .child(badge(
                                format!("≤ {} MiB 总计", VIEWER_MAX_BYTES / 1_048_576),
                                BadgeTone::Neutral,
                                t,
                            ))
                            .child(badge("逐页授权", BadgeTone::Muted, t)),
                    )
                    .child(
                        div()
                            .text_size(t.text_xs)
                            .text_color(t.text_muted)
                            .child(format!(
                                "{check} 仅允许插件读取所选文件，不授予目录、网络或写入权限。退出或到期即撤销。"
                            )),
                    );
            } else {
                verify_card = verify_card.border_color(t.danger).child(
                    div()
                        .text_size(t.text_xs)
                        .text_color(t.danger)
                        .child("此内容入口未声明单文件查看功能，不能打开所选文件。"),
                );
            }
            cards = cards.child(verify_card);
        } else {
            cards = cards.child(
                inset_card(4., t).child(
                    div()
                        .text_size(t.text_sm)
                        .text_color(t.text_muted)
                        .child("此插件声明了内容入口。能否处理所选格式尚未确认。"),
                ),
            );
        }

        cards.child(
            hstack(6.)
                .w_full()
                .px(px(10.))
                .py(px(6.))
                .rounded(t.r_sm)
                .bg(t.bg)
                .border_1()
                .border_color(if list.checked && !can_open {
                    t.danger
                } else {
                    t.line
                })
                .child(div().flex_none().size(px(6.)).bg(t.text_dim))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child("尚未运行插件或读取文件内容。"),
                ),
        )
    }

    fn summary(&self, host: &Desktop, cx: &Context<Desktop>) -> String {
        let Some(list) = &self.candidates else {
            return self.notice.to_owned();
        };
        if !host.viewer_current(self, cx) {
            return CHANGED.to_owned();
        }
        if list.checking {
            return "正在复核所选插件的安装记录和包摘要…".to_owned();
        }
        let Some((_, selected, _)) = list.current(host.plugin_center.read(cx), self.target.profile)
        else {
            return CHANGED.to_owned();
        };
        let offer = &list.offers[list.row];
        if let Some(active) = &self.active {
            return active
                .page
                .as_ref()
                .and_then(|page| {
                    self.reading
                        .visible(selected.id(), selected.version(), page, host.appearance)
                })
                .unwrap_or_else(|| "正在核验所选文件并请求本页内容…".to_owned());
        }
        let surface = match offer.surface() {
            Some(ViewerSurface::Sidebar) => "侧栏",
            Some(ViewerSurface::Dock) => "停靠面板",
            Some(ViewerSurface::Modal) => "对话框",
            None => "单文件查看器（实验）",
        };
        let mut text = format!(
            "{}\n候选 {} / {} · {} {}\n声明的内容入口 · {surface}\n",
            list.selection.description(),
            list.row + 1,
            list.offers.len(),
            selected.id(),
            selected.version(),
        );
        if list.checked {
            let hash = hex_encode(&selected.sha256());
            let grouped = hash
                .as_bytes()
                .chunks(16)
                .map(String::from_utf8_lossy)
                .collect::<Vec<_>>()
                .join(" ");
            text.push_str(&format!(
                "已核对安装包 · {}\nSHA-256 · {grouped}\n",
                selected.source().repository
            ));
            if let Some(spec) = offer.viewer() {
                let check = if spec.prefix_len() == 0 {
                    "扩展名符合声明，实际内容仍需查看器确认。"
                } else {
                    "授权后，应用会先核对文件开头是否符合声明。"
                };
                text.push_str(&format!(
                    "{check}\n仅允许插件读取所选文件，不授予目录、网络或写入权限。打开和每次翻页分别授权，单次最多读取 {VIEWER_MAX_READS} 块，每块 {} MiB，合计最多 {} MiB。退出或到期即撤销。",
                    CHUNK_LIMIT / 1_048_576, VIEWER_MAX_BYTES / 1_048_576,
                ));
            } else {
                text.push_str("此内容入口未声明单文件查看功能，不能打开所选文件。");
            }
        } else {
            text.push_str("此插件声明了内容入口。能否处理所选格式尚未确认。");
        }
        text.push_str("\n尚未运行插件或读取文件内容。");
        text
    }
}

/// Render only the validated literal. Guest text cannot create a link,
/// command, path or native control.
pub(super) fn page_text(id: &str, version: &str, page: &ViewerResult) -> Option<String> {
    let ViewerResult::Display {
        title,
        text,
        locator,
        ..
    } = page
    else {
        return None;
    };
    Some(format!(
        "{id} {version} · 位置 {locator}\n{title}\n\n{text}"
    ))
}

impl Desktop {
    pub(in crate::ui) fn viewer_picker_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = &self.viewer_picker else {
            return;
        };
        if picker.reading.find_field().is_some() && !self.viewer_current(picker, cx) {
            if let Some(picker) = &mut self.viewer_picker {
                picker.stop(CHANGED, window, cx);
            }
            return;
        }
        let stroke = &event.keystroke;
        let controls = picker.controls.clone();
        let field = picker.reading.find_field().map(|input| input.read(cx));
        if field.is_some_and(|input| input.draft.mark.is_some()) {
            return;
        }
        if !event.is_held
            && stroke.key == "f"
            && stroke.modifiers == gpui::Modifiers::secondary_key(cx)
        {
            if let Some(input) = field {
                let target = input.focus.clone();
                window.focus(&target, cx);
            } else {
                self.viewer_action(&controls, Action::Read(Control::Find), window, cx);
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        if stroke.modifiers.platform || stroke.modifiers.control || stroke.modifiers.alt {
            return;
        }
        let editing = field.is_some_and(|input| input.focus.is_focused(window));
        if stroke.key == "f6"
            && let Some(input) = field
        {
            let target = if editing {
                picker.document.clone()
            } else {
                input.focus.clone()
            };
            window.focus(&target, cx);
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        match stroke.key.as_str() {
            "escape" if !event.is_held && field.is_some() => {
                self.viewer_action(&controls, Action::Read(Control::CloseFind), window, cx);
            }
            "escape" if !event.is_held => self.viewer_action(&controls, Action::Back, window, cx),
            "enter" | "f3"
                if !event.is_held && field.is_some() && (editing || stroke.key == "f3") =>
            {
                let control = if stroke.modifiers.shift {
                    Control::FindPrevious
                } else {
                    Control::FindNext
                };
                self.viewer_action(&controls, Action::Read(control), window, cx);
            }
            "tab" | "f6" => {
                let chain = picker
                    .showing_page()
                    .then_some(&picker.document)
                    .into_iter()
                    .chain(field.map(|input| &input.focus))
                    .chain(controls.iter().map(|(_, focus)| focus))
                    .collect::<Vec<_>>();
                let count = chain.len();
                let current = chain.iter().position(|focus| focus.is_focused(window));
                let step = if stroke.modifiers.shift { count - 1 } else { 1 };
                let next = current.map_or(0, |row| (row + step) % count);
                let target = chain[next].clone();
                window.focus(&target, cx);
            }
            _ if editing => return,
            key @ ("left" | "right") if controls.iter().any(|(a, _)| *a == Action::Next) => {
                let action = if key == "left" {
                    Action::Previous
                } else {
                    Action::Next
                };
                self.viewer_action(&controls, action, window, cx);
            }
            key @ ("left" | "right" | "+" | "=" | "-") if picker.document.is_focused(window) => {
                let action = Action::Read(match key {
                    "left" => Control::Previous,
                    "right"
                        if controls
                            .iter()
                            .any(|(a, _)| *a == Action::Read(Control::Start)) =>
                    {
                        Control::Start
                    }
                    "right" => Control::Next,
                    "-" => Control::Smaller,
                    _ => Control::Larger,
                });
                if !controls.iter().any(|(a, _)| *a == action) {
                    return;
                }
                self.viewer_action(&controls, action, window, cx);
            }
            key @ ("up" | "down" | "pageup" | "pagedown" | "home" | "end") => {
                let mut offset = picker.scroll.offset();
                let height = f32::from(picker.scroll.bounds().size.height);
                let top = -f32::from(offset.y);
                let target = reading::scroll(key, top, picker.scroll.max_offset().y.into(), height);
                // At a passage boundary continue only within this displayed
                // page. No arrow or page key can request another guest read.
                if top == target
                    && height > 0.
                    && !event.is_held
                    && picker.document.is_focused(window)
                    && matches!(key, "pageup" | "pagedown")
                {
                    let action = Action::Read(if key == "pageup" {
                        Control::Previous
                    } else {
                        Control::Next
                    });
                    if controls.iter().any(|(a, _)| *a == action) {
                        self.viewer_action(&controls, action, window, cx);
                    }
                } else {
                    offset.y = px(-target);
                    picker.scroll.set_offset(offset);
                    cx.notify();
                }
            }
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(in crate::ui) fn viewer_picker_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let picker = self.viewer_picker.as_ref()?;
        // Host-controlled verification and viewer dialog always uses host appearance.
        let t = self.appearance.tokens();
        let text = picker.summary(self, cx);
        let document = picker.showing_page() && self.viewer_current(picker, cx);
        let heading = if picker.active.is_some() {
            "查看器 · 插件纯文本"
        } else {
            "核对内容查看器"
        };
        let checked = picker.candidates.as_ref().is_some_and(|list| list.checked);
        let checking = picker.candidates.as_ref().is_some_and(|list| list.checking);

        let mut row = div()
            .w_full()
            .flex_none()
            .px(px(14.))
            .py(px(10.))
            .bg(t.bg)
            .border_t_1()
            .border_color(t.line)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.));
        for &(action, ref focus) in picker.controls.iter() {
            let controls = picker.controls.clone();
            let (id, label) = action.label(
                picker.active.is_some(),
                self.appearance,
                picker.reading.remembered,
            );
            let (variant, leading) = match action {
                Action::Open | Action::Check => (ButtonVariant::Primary, Some(Glyph::Check)),
                Action::Back if picker.active.is_some() => {
                    (ButtonVariant::Danger, Some(Glyph::Close))
                }
                Action::Back => (ButtonVariant::Secondary, None),
                Action::Previous | Action::PreviousPage => {
                    (ButtonVariant::Secondary, Some(Glyph::Prev))
                }
                Action::Next | Action::NextPage => (ButtonVariant::Secondary, Some(Glyph::Next)),
                Action::LocatePage => (ButtonVariant::Secondary, Some(Glyph::Bookmark)),
                Action::Read(Control::Find) => (ButtonVariant::Chip, Some(Glyph::Search)),
                Action::Read(Control::CloseFind) => (ButtonVariant::Secondary, Some(Glyph::Close)),
                Action::Read(Control::Smaller) => (ButtonVariant::Chip, Some(Glyph::Minus)),
                Action::Read(Control::Larger) => (ButtonVariant::Chip, Some(Glyph::Plus)),
                Action::Read(Control::Remember | Control::Save | Control::Locate) => {
                    (ButtonVariant::Chip, Some(Glyph::Bookmark))
                }
                Action::Read(Control::Forget) => (ButtonVariant::Danger, None),
                Action::Read(_) => (ButtonVariant::Chip, None),
            };
            let btn = style_button(
                command_button(id, label, focus, cx, move |host, window, cx| {
                    host.viewer_action(&controls, action, window, cx);
                }),
                ButtonStyle::new(variant, ButtonSize::Sm),
                t,
            );
            let icon_color = match variant {
                ButtonVariant::Primary => t.on_accent,
                ButtonVariant::Danger => t.danger,
                _ => t.text_dim,
            };
            let btn = if let Some(glyph) = leading {
                btn.child(icons::render(glyph, IconSize::Sm, icon_color, t))
                    .child(label)
            } else {
                btn.child(label)
            };
            row = row.child(btn);
        }
        let size = window.viewport_size();
        let width = (f32::from(size.width) - 24.).clamp(280., (740. * t.ui_scale).min(800.));
        let page = picker
            .active
            .as_ref()
            .filter(|_| document)
            .and_then(|active| active.page.as_ref());
        let field = page.and_then(|_| picker.reading.find_field()).cloned();
        let reserve = if field.is_some() {
            348.
        } else if document {
            284.
        } else {
            196.
        };
        let height = (f32::from(size.height) - reserve).clamp(72., 600.);
        let feedback = page.and_then(|page| {
            picker
                .reading
                .find_feedback(page, text.len(), self.appearance, cx)
        });
        let status = field.as_ref().map(|_| {
            feedback.as_ref().map_or_else(
                || {
                    self.appearance
                        .label(
                            "仅查找本页正文 · F6 切换查找框和正文",
                            "Current page text only · F6 switches between find and text",
                        )
                        .to_owned()
                },
                |(message, _)| message.clone(),
            )
        });
        let description = status.clone().unwrap_or_else(|| self.appearance.label(
            "左右键逐段阅读，加减键调整字号，翻页键滚动一屏。读取其他页面须另行允许。",
            "Use Left and Right for passages, plus and minus for size, and Page Up and Page Down for scrolling. Other pages require permission.",
        ).to_owned());
        let mut literal = StyledText::new(text.clone());
        if let Some((_, Some(range))) = &feedback {
            literal = literal.with_highlights([(
                range.clone(),
                HighlightStyle {
                    background_color: Some(t.accent.into()),
                    color: Some(t.on_accent.into()),
                    ..Default::default()
                },
            )]);
        }
        let layout = literal.layout().clone();
        let source = page.and_then(|page| picker.reading.source_range(page));
        let scroll = picker.scroll.clone();
        let viewport = picker.reading.viewport.clone();

        let header = div()
            .w_full()
            .flex_none()
            .px(px(14.))
            .py(t.sp_2)
            .bg(t.bg)
            .border_b_1()
            .border_color(t.line)
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .child(
                hstack(8.)
                    .flex_1()
                    .min_w_0()
                    .child(div().flex_none().size(px(6.)).bg(t.accent))
                    .child(
                        ellipsis_text(heading)
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(t.text_lg)
                            .text_color(t.text),
                    ),
            )
            .child(
                hstack(4.)
                    .flex_none()
                    .when(document, |badges| {
                        badges
                            .child(badge("只读正文", BadgeTone::Accent, t))
                            .when(picker.reading.remembered, |b| {
                                b.child(badge("已设书签", BadgeTone::Neutral, t))
                            })
                    })
                    .when(!document, |badges| {
                        badges.when_some(picker.candidates.as_ref(), |b, list| {
                            b.child(badge(
                                format!("{} / {}", list.row + 1, list.offers.len()),
                                BadgeTone::Neutral,
                                t,
                            ))
                            .child(if checking {
                                badge("核对中…", BadgeTone::Accent, t)
                            } else if checked {
                                badge("已核对安装包", BadgeTone::Accent, t)
                            } else {
                                badge("待核对", BadgeTone::Muted, t)
                            })
                        })
                    }),
            );

        let summary_content: AnyElement = if document {
            literal.into_any_element()
        } else {
            picker
                .verification_card(self, &text, t, cx)
                .into_any_element()
        };

        let body = vstack(10.)
            .id("viewer-body")
            .w_full()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(14.))
            .when_some(field, |card, input| {
                card.child(div().id(("viewer-find", input.entity_id())).child(input))
            })
            .when_some(status, |card, message| {
                card.child(
                    div()
                        .id("viewer-find-result")
                        .accessibility_id("viewer-find-result")
                        .role(Role::Status)
                        .a11y_synthetic_children(|tree| {
                            tree.parent_node().set_live(accesskit::Live::Polite)
                        })
                        .aria_label(message.clone())
                        .px(px(10.))
                        .py(px(5.))
                        .rounded(t.r_sm)
                        .bg(t.bg)
                        .border_1()
                        .border_color(t.line)
                        .text_size(t.text_xs)
                        .text_color(t.text_muted)
                        .child(message),
                )
            })
            .child(
                div()
                    .on_children_prepainted(move |_, window, _| {
                        if let Some(range) = &source {
                            viewport.measured(&layout, range.clone(), &scroll, window);
                        }
                    })
                    .id("viewer-summary")
                    .accessibility_id("viewer-summary")
                    .when(document, |body| {
                        body.when_some(picker.reading.size(), |b, size| b.text_size(px(size)))
                            .line_height(relative(1.55))
                            .track_focus(&picker.document)
                            .role(Role::Document)
                            .aria_label(self.appearance.label("查看器正文", "Viewer text"))
                            .aria_description(description)
                            .aria_value(text.clone())
                            .rounded(t.r_md)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .focus_visible(move |s| s.border_color(t.accent))
                            .p(px(12.))
                    })
                    .when(!document, |body| {
                        body.role(Role::Status).aria_label(text.clone())
                    })
                    .max_h(px(height))
                    .overflow_y_scroll()
                    .track_scroll(&picker.scroll)
                    .child(summary_content),
            )
            .when_some(
                picker.reading.notice(self.appearance).filter(|_| document),
                |card, message| {
                    card.child(
                        div()
                            .id("viewer-reading-status")
                            .role(Role::Status)
                            .accessibility_id("viewer-reading-status")
                            .aria_label(message)
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(t.r_sm)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .text_size(t.text_xs)
                            .text_color(t.text_muted)
                            .child(message),
                    )
                },
            );

        let dialog = div()
            .id(&picker.controls[0].1)
            .role(Role::Dialog)
            .accessibility_id("viewer-dialog")
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(heading)
            .w(px(width))
            .max_h(px((f32::from(size.height) - 20.).max(120.)))
            .flex()
            .flex_col()
            .rounded(t.r_lg)
            .border_1()
            .border_color(if !document && checked {
                t.accent
            } else {
                t.line_strong
            })
            .bg(t.surface)
            .shadow(t.elevation_shadow())
            .overflow_hidden()
            .font_family(t.font_ui)
            .text_color(t.text)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(header)
            .child(body)
            .child(row);

        Some(modal_backdrop("viewer-backdrop", px(0.), t).child(dialog))
    }
}
