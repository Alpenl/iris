use super::{Desktop, Item, Page, Palette, Row};
use crate::ui::{ACCENT, HOVER, LINE, SECONDARY, TEXT, controls::command_button};
use gpui::{AnyElement, Context, MouseButton, Role, Window, div, prelude::*, px, rgb, rgba};

impl Desktop {
    pub(in crate::ui) fn palette_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let keys = self.keymap.keys(
            iris_app::shortcuts::Command::OpenPalette,
            self.shortcut_content(),
        );
        command_button(
            "open-palette",
            "命令面板",
            &self.palette_focus,
            cx,
            |view, window, cx| view.begin_palette(false, window, cx),
        )
        .when(!keys.is_empty(), |v| v.aria_description(keys.join("、")))
        .flex_none()
        .px(px(6.))
        .py(px(3.))
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .hover(|v| v.bg(rgb(HOVER)))
        .focus_visible(|v| v.border_color(rgb(ACCENT)))
        .child("命令面板")
    }

    fn palette_row(
        &self,
        row: &Row,
        index: usize,
        selected: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let result = &row.result;
        let id = match result.item {
            Item::Run(cmd) => format!("palette-{}", cmd.id()),
            Item::Page(Page::Editor(_, cmd)) => format!("binding-{}", cmd.id()),
            Item::Scheme(scheme) => format!("scheme-{}", scheme.id()),
            Item::Feedback => "palette-feedback".into(),
            Item::Plugins => "palette-plugins".into(),
            Item::Page(Page::Guide) => "palette-guide".into(),
            _ => format!("palette-row-{index}"),
        };
        let origin = row.focus.clone();
        command_button(
            id,
            result.name.clone(),
            &row.focus,
            cx,
            move |view, window, cx| view.activate_row(&origin, window, cx),
        )
        .when(!result.hint.is_empty() && result.hint != "›", |v| {
            v.aria_description(result.hint.clone())
        })
        .flex()
        .flex_none()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(10.))
        .py(px(7.))
        .border_1()
        .border_color(rgba(0))
        .when(selected, |v| v.bg(rgb(HOVER)))
        .cursor_pointer()
        .hover(|v| v.bg(rgb(HOVER)))
        .focus_visible(|v| v.border_color(rgb(ACCENT)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(result.name.clone()),
        )
        .when(!result.hint.is_empty(), |v| {
            v.child(
                div()
                    .max_w(px(216.))
                    .truncate()
                    .text_color(rgb(SECONDARY))
                    .child(result.hint.clone()),
            )
        })
        .into_any_element()
    }

    fn page_tip(&self, panel: &Palette) -> Option<String> {
        let text = match panel.page {
            Page::Guide => {
                "拖入文件或文件夹，或从下方打开。播放时可用时间跳转代替拖动。Tab 遍历控件，F6 切换区域，Esc 返回。反馈可在本机预览和导出。"
            }
            Page::Settings => "更改适用于当前窗口。播放时可调整速度和音频。",
            Page::Schemes => {
                "完整导入会替换当前窗口的全部键位。只需一种内容时，请到对应快捷键页导入或导出。"
            }
            Page::Keys(_) => "导入和导出仅限此类别。命令能否执行取决于当前媒体和已启用的功能。",
            Page::Editor(scope, command) => {
                let keys = self.keymap.keys(command, scope);
                let hint = if keys.is_empty() {
                    "该项尚未分配可用的快捷键。".to_owned()
                } else {
                    format!("当前快捷键为 {}。", keys.join("、"))
                };
                return Some(format!("{hint}Tab 和 F6 保留给焦点导航。"));
            }
            Page::Commands => return None,
        };
        Some(text.to_owned())
    }

    fn palette_content(&self, panel: &Palette, window: &Window, cx: &Context<Self>) -> AnyElement {
        let label = if panel.nav.history.is_empty() {
            "关闭"
        } else {
            "返回"
        };
        let origin = panel.back.clone();
        let back = command_button(
            "palette-back",
            label,
            &panel.back,
            cx,
            move |view, window, cx| view.back_palette(&origin, window, cx),
        )
        .px(px(10.))
        .py(px(3.))
        .border_1()
        .border_color(rgb(LINE))
        .cursor_pointer()
        .hover(|v| v.bg(rgb(HOVER)))
        .focus_visible(|v| v.border_color(rgb(ACCENT)))
        .child(label);
        let search = panel.field.read(cx).focus.is_focused(window);
        let status = panel
            .status
            .or((!panel.invalid && panel.rows.is_empty()).then_some("没有匹配的命令"));
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .child(div().flex_1().truncate().child(panel.page.title()))
                    .child(back),
            )
            .child(panel.field.clone())
            .when_some(self.page_tip(panel), |v, tip| {
                v.child(div().flex_none().text_color(rgb(SECONDARY)).child(tip))
            })
            .when_some(status, |v, text| {
                v.child(
                    div()
                        .id("palette-status")
                        .role(Role::Status)
                        .aria_label(text)
                        .text_color(rgb(SECONDARY))
                        .child(text),
                )
            })
            .child(
                div()
                    .id("palette-results")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&panel.scroll)
                    .flex()
                    .flex_col()
                    .children(panel.rows.iter().enumerate().map(|(i, row)| {
                        let selected = (search && i == 0) || row.focus.is_focused(window);
                        self.palette_row(row, i, selected, cx)
                    })),
            )
            .into_any_element()
    }

    pub(in crate::ui) fn palette_overlay(
        &self,
        panel: &Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let viewport = window.viewport_size();
        let width = (f32::from(viewport.width) - 24.).clamp(1., 560.);
        let top = (f32::from(viewport.height) * 0.08).clamp(12., 56.);
        let height = (f32::from(viewport.height) - top - 12.).clamp(1., 440.);
        let origin = panel.back.clone();
        let (title, content) = match &panel.prompt {
            Some(prompt) => (prompt.title.to_owned(), self.prompt_content(prompt, cx)),
            None => (panel.page.title(), self.palette_content(panel, window, cx)),
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(px(top))
            .occlude()
            .bg(rgba(0x00000066))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| view.back_palette(&origin, window, cx)),
            )
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_pinch(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id(("palette", panel.field.entity_id()))
                    .role(Role::Dialog)
                    .aria_label(title)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .w(px(width))
                    .h(px(height))
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .p(px(12.))
                    .border_1()
                    .border_color(rgb(LINE))
                    .bg(rgb(0x191a1d))
                    .text_color(rgb(TEXT))
                    .child(content),
            )
    }
}
