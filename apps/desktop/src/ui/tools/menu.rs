//! The tabs that do not fit beside the others.
use super::{Desktop, Tab};
use crate::ui::{
    controls::command_button,
    kit::{self, MenuScroll},
};
use gpui::{Context, FocusHandle, KeyDownEvent, Role, Window, prelude::*, px};
use std::rc::Rc;

const WIDTH: f32 = 220.;

pub(super) struct Menu {
    pub half: usize,
    rows: Vec<(Tab, FocusHandle)>,
    scroll: MenuScroll,
}

impl Desktop {
    pub(in crate::ui) fn tools_menu_open(&self) -> bool {
        self.tools.menu.is_some()
    }

    pub(super) fn show_tools_menu(
        &mut self,
        half: usize,
        tabs: Vec<Tab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() {
            return;
        }
        let rows: Vec<_> = tabs
            .into_iter()
            .map(|tab| (tab, cx.focus_handle()))
            .collect();
        let Some((_, first)) = rows.first() else {
            return;
        };
        window.focus(first, cx);
        self.tools.menu = Some(Rc::new(Menu {
            half,
            rows,
            scroll: MenuScroll::default(),
        }));
        cx.notify();
    }

    fn dismiss_tools_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(menu) = self.tools.menu.take() {
            window.focus(&self.tools.more[menu.half], cx);
            cx.notify();
        }
    }

    pub(in crate::ui) fn tools_menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(menu) = self.tools.menu.clone() else {
            return;
        };
        if event.keystroke.key == "escape" {
            self.dismiss_tools_menu(window, cx);
        } else {
            let rows: Vec<_> = menu.rows.iter().map(|(_, focus)| focus).collect();
            if !kit::menu_step(&rows, &event.keystroke, window, cx) {
                return;
            }
            cx.notify();
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(in crate::ui) fn tools_menu_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let menu = self.tools.menu.as_ref()?;
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let lines = menu.rows.iter().map(|(tab, focus)| {
            let (name, chosen) = (self.tab_name(tab, a), tab.clone());
            let button = command_button(
                "tools-menu-row",
                name.clone(),
                focus,
                cx,
                move |view, window, cx| view.choose_tab(&chosen, window, cx),
            );
            let line = kit::menu_line(button, t)
                .child(kit::ellipsis_text(name).flex_1())
                .when(self.tools.layout.news(tab), |line| {
                    line.child(super::area::dot(t))
                });
            (focus.is_focused(window), line.into_any_element())
        });
        let view = window.viewport_size();
        let anchor = self.tools.anchors[menu.half].get();
        let (gap, width) = (px(6.), WIDTH * t.ui_scale.max(1.));
        let right = (view.width - anchor.right())
            .min(view.width - px(width) - gap)
            .max(gap);
        let top = anchor.bottom() + px(4.);
        let height = f32::from(view.height - top - gap).max(120.);
        let panel = kit::menu_panel(
            "tools-menu",
            width,
            height,
            &menu.scroll,
            lines.collect(),
            t,
        )
        .right(right)
        .top(top)
        .role(Role::Dialog)
        .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
        .aria_label(a.label("更多面板", "More panels"))
        .font_family(t.font_ui)
        .text_color(t.text);
        let weak = cx.weak_entity();
        Some(
            kit::menu_backdrop("tools-menu-backdrop", move |window, cx| {
                _ = weak.update(cx, |view, cx| view.dismiss_tools_menu(window, cx));
            })
            .child(panel),
        )
    }
}
