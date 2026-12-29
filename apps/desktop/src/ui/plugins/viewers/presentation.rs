//! Rebuild native controls for each new target. Retained accessibility
//! actions cannot select a different plugin after navigation.
use super::{Action, CHANGED, Desktop, Picker};
use crate::ui::{ACCENT, HOVER, LINE, TEXT, kit::command_button};
use gpui::{
    Context, Div, KeyDownEvent, Role, ScrollHandle, Window, div, prelude::*, px, rgb, rgba,
};
use iris_base::text::hex_encode;
use iris_plugin_host::manifest::ViewerSurface;
use std::rc::Rc;

impl Action {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Back => ("viewer-return", "返回原列表"),
            Self::Previous => ("viewer-previous", "上一个"),
            Self::Next => ("viewer-next", "下一个"),
            Self::Check => ("viewer-check", "核对此候选"),
        }
    }
}

impl Picker {
    pub(super) fn mount(&mut self, focus: Action, window: &mut Window, cx: &mut Context<Desktop>) {
        let mut actions = vec![Action::Back];
        if let Some(list) = &self.candidates
            && !list.checking
        {
            if list.offers.len() > 1 {
                actions.extend([Action::Previous, Action::Next]);
            }
            if !list.checked {
                actions.push(Action::Check);
            }
        }
        self.controls = Rc::new(
            actions
                .into_iter()
                .map(|action| (action, cx.focus_handle()))
                .collect(),
        );
        self.scroll = ScrollHandle::new();
        let selected = self
            .controls
            .iter()
            .find(|(a, _)| *a == focus)
            .unwrap_or(&self.controls[0]);
        window.focus(&selected.1, cx);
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
        let surface = match offer.surface() {
            ViewerSurface::Sidebar => "侧栏",
            ViewerSurface::Dock => "停靠面板",
            ViewerSurface::Modal => "对话框",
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
                "已核对安装包 · {}\nSHA-256 · {grouped}\n本版本尚不支持通过此内容入口打开任意文件。请返回原列表。",
                selected.source().repository,
            ));
        } else {
            text.push_str("此插件声明了内容入口。能否处理所选格式尚未确认。");
        }
        text.push_str("\n未运行插件，未读取文件内容，也未授予文件权限。");
        text
    }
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
        let stroke = &event.keystroke;
        if stroke.modifiers.platform || stroke.modifiers.control || stroke.modifiers.alt {
            return;
        }
        let controls = picker.controls.clone();
        match stroke.key.as_str() {
            "escape" if !event.is_held => self.viewer_action(&controls, Action::Back, window, cx),
            "tab" | "f6" => {
                let count = controls.len();
                let current = controls
                    .iter()
                    .position(|(_, focus)| focus.is_focused(window));
                let step = if stroke.modifiers.shift { count - 1 } else { 1 };
                let next = current.map_or(0, |row| (row + step) % count);
                window.focus(&controls[next].1, cx);
            }
            key @ ("left" | "right") if controls.iter().any(|(a, _)| *a == Action::Next) => {
                let action = if key == "left" {
                    Action::Previous
                } else {
                    Action::Next
                };
                self.viewer_action(&controls, action, window, cx);
            }
            key @ ("up" | "down" | "pageup" | "pagedown" | "home" | "end") => {
                let mut offset = picker.scroll.offset();
                match key {
                    "up" | "pageup" => offset.y += px(48.),
                    "down" | "pagedown" => offset.y -= px(48.),
                    "home" => offset.y = px(0.),
                    _ => offset.y = -picker.scroll.max_offset().y,
                }
                picker.scroll.set_offset(offset);
                cx.notify();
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
        let mut row = div().flex().flex_wrap().gap(px(6.));
        for &(action, ref focus) in picker.controls.iter() {
            let controls = picker.controls.clone();
            let (id, label) = action.label();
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
        let width = (f32::from(size.width) - 20.).clamp(260., 560.);
        let height = (f32::from(size.height) - 156.).clamp(64., 300.);
        let dialog = div()
            .id(&picker.controls[0].1)
            .role(Role::Dialog)
            .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
            .aria_label("核对内容查看器")
            .w(px(width))
            .flex()
            .flex_col()
            .p(px(16.))
            .gap(px(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(0x191a1d))
            .text_color(rgb(TEXT))
            .child(div().text_size(px(16.)).child("核对内容查看器"))
            .child(
                div()
                    .id("viewer-summary")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .max_h(px(height))
                    .overflow_y_scroll()
                    .track_scroll(&picker.scroll)
                    .child(text),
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
