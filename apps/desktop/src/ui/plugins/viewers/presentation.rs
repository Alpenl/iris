//! Rebuild native controls for each new target. Retained accessibility
//! actions cannot select a different plugin after navigation.
use super::{
    Action, CHANGED, Desktop, Picker,
    reading::{self, Control},
};
use crate::ui::{
    ACCENT, HOVER, LINE, TEXT,
    kit::{Appearance, command_button},
};
use gpui::{
    Context, Div, HighlightStyle, KeyDownEvent, Role, ScrollHandle, StyledText, Window, div,
    prelude::*, px, rgb, rgba,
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
    ) -> Option<Div> {
        let picker = self.viewer_picker.as_ref()?;
        let text = picker.summary(self, cx);
        let document = picker.showing_page() && self.viewer_current(picker, cx);
        let heading = if picker.active.is_some() {
            "查看器 · 插件纯文本"
        } else {
            "核对内容查看器"
        };
        let mut row = div().flex().flex_wrap().gap(px(6.));
        for &(action, ref focus) in picker.controls.iter() {
            let controls = picker.controls.clone();
            let (id, label) = action.label(
                picker.active.is_some(),
                self.appearance,
                picker.reading.remembered,
            );
            row = row.child(
                command_button(id, label, focus, cx, move |host, window, cx| {
                    host.viewer_action(&controls, action, window, cx);
                })
                .cursor_pointer()
                .px(px(10.))
                .py(px(5.))
                .border_1()
                .border_color(rgb(LINE))
                .hover(|s| s.bg(rgb(HOVER)))
                .focus_visible(|s| s.border_color(rgb(ACCENT)))
                .child(label),
            );
        }
        let size = window.viewport_size();
        let width = (f32::from(size.width) - 20.).clamp(260., 720.);
        let page = picker
            .active
            .as_ref()
            .filter(|_| document)
            .and_then(|active| active.page.as_ref());
        let field = page.and_then(|_| picker.reading.find_field()).cloned();
        let reserve = if field.is_some() {
            342.
        } else if document {
            280.
        } else {
            180.
        };
        let height = (f32::from(size.height) - reserve).clamp(64., 600.);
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
                    background_color: Some(rgb(ACCENT).into()),
                    color: Some(rgb(0x101113).into()),
                    ..Default::default()
                },
            )]);
        }
        let layout = literal.layout().clone();
        let source = page.and_then(|page| picker.reading.source_range(page));
        let scroll = picker.scroll.clone();
        let viewport = picker.reading.viewport.clone();
        let dialog = div()
            .id(&picker.controls[0].1)
            .role(Role::Dialog)
            .accessibility_id("viewer-dialog")
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label(heading)
            .w(px(width))
            .max_h(px((f32::from(size.height) - 16.).max(80.)))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x191a1d))
            .text_color(rgb(TEXT))
            .child(div().text_size(px(16.)).child(heading))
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
                            .track_focus(&picker.document)
                            .role(Role::Document)
                            .aria_label(self.appearance.label("查看器正文", "Viewer text"))
                            .aria_description(description)
                            .aria_value(text.clone())
                            .border_1()
                            .border_color(rgb(LINE))
                            .focus_visible(|s| s.border_color(rgb(ACCENT)))
                            .p(px(8.))
                    })
                    .when(!document, |body| {
                        body.role(Role::Status).aria_label(text.clone())
                    })
                    .max_h(px(height))
                    .overflow_y_scroll()
                    .track_scroll(&picker.scroll)
                    .child(literal),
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
                            .child(message),
                    )
                },
            )
            .child(row);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000070))
                .child(dialog),
        )
    }
}
