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
    rows: Vec<(Tab, FocusHandle)>,
    scroll: MenuScroll,
}

#[derive(Debug, PartialEq, Eq)]
enum ReturnTo {
    Selected,
    More,
}

fn focus_after_fit<'a>(
    hidden: &[Tab],
    menu: Option<impl Iterator<Item = &'a Tab>>,
    more_focused: bool,
    focused: impl Fn(&Tab) -> bool,
) -> Option<ReturnTo> {
    let changed = menu.is_some_and(|rows| rows.ne(hidden));
    if hidden.is_empty() {
        (changed || more_focused).then_some(ReturnTo::Selected)
    } else {
        (changed || hidden.iter().any(focused)).then_some(ReturnTo::More)
    }
}

impl Desktop {
    pub(in crate::ui) fn tools_menu_open(&self) -> bool {
        self.tools.menu.is_some()
    }

    pub(super) fn show_tools_menu(
        &mut self,
        tabs: Vec<Tab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.modal_open() || self.choosing || self.tools.front().is_none() {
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
            rows,
            scroll: MenuScroll::default(),
        }));
        cx.notify();
    }

    /// A resize can hide the focused tab or remove More altogether. An
    /// expired plugin can change the menu without any pointer input.
    pub(super) fn sync_tools_menu(
        &mut self,
        hidden: &[Tab],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rows = self
            .tools
            .menu
            .as_ref()
            .map(|menu| menu.rows.iter().map(|(tab, _)| tab));
        let focused = |tab: &Tab| {
            self.tools
                .handles
                .get(tab)
                .is_some_and(|h| h.is_focused(window))
        };
        let Some(target) =
            focus_after_fit(hidden, rows, self.tools.more.is_focused(window), focused)
        else {
            return;
        };
        self.tools.menu = None;
        // Move focus only once the new row has been mounted.
        cx.defer_in(window, move |view, window, cx| {
            if view.modal_open() || view.choosing {
                return;
            }
            let Some(front) = view.tools.front() else {
                return;
            };
            if target == ReturnTo::More {
                window.focus(&view.tools.more, cx);
            } else if let Some(tab) = view.tools.handles.get(front) {
                window.focus(tab, cx);
            }
        });
    }

    fn dismiss_tools_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools.menu.take().is_some() {
            window.focus(&self.tools.more, cx);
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
            let origin = Rc::downgrade(menu);
            let button = command_button(
                tab.control_id(),
                name.clone(),
                focus,
                cx,
                move |view, window, cx| {
                    if origin.upgrade().is_some() && view.tools.handles.contains_key(&chosen) {
                        view.choose_tab(&chosen, window, cx);
                    }
                },
            );
            let line = kit::menu_line(button, t)
                .child(kit::ellipsis_text(name).flex_1())
                .when(self.tools.layout.news(tab), |line| {
                    line.child(super::area::dot(t))
                });
            (focus.is_focused(window), line.into_any_element())
        });
        let view = window.viewport_size();
        let anchor = self.tools.anchor.get();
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
        let origin = Rc::downgrade(menu);
        Some(
            kit::menu_backdrop("tools-menu-backdrop", move |window, cx| {
                if origin.upgrade().is_some() {
                    _ = weak.update(cx, |view, cx| view.dismiss_tools_menu(window, cx));
                }
            })
            .child(panel),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resizing_or_losing_a_panel_leaves_focus_on_a_visible_control() {
        let hidden = [Tab::Notes, Tab::Script("demo/details".into())];
        let rows = || Some(hidden.iter());
        let closed = || None::<std::slice::Iter<'_, Tab>>;
        let none = |_: &Tab| false;
        let notes = |tab: &Tab| *tab == Tab::Notes;
        assert_eq!(focus_after_fit(&hidden, rows(), false, none), None);
        assert_eq!(
            focus_after_fit(&[], rows(), false, none),
            Some(ReturnTo::Selected)
        );
        assert_eq!(
            focus_after_fit(&hidden[..1], rows(), false, none),
            Some(ReturnTo::More)
        );
        assert_eq!(
            focus_after_fit(&[], closed(), true, none),
            Some(ReturnTo::Selected)
        );
        assert_eq!(
            focus_after_fit(&hidden, closed(), false, notes),
            Some(ReturnTo::More)
        );
        assert_eq!(focus_after_fit(&hidden[1..], closed(), false, notes), None);
    }

    #[test]
    fn hidden_tabs_have_distinct_accessibility_ids() {
        let tabs = [
            Tab::Files,
            Tab::Notes,
            Tab::Script("demo/files".into()),
            Tab::Script("demo/notes".into()),
        ];
        let ids: std::collections::HashSet<_> = tabs.iter().map(Tab::control_id).collect();
        assert_eq!(ids.len(), tabs.len());
    }
}
