//! A plugin panel in a window of its own. The player still owns the panel and
//! draws it, so its grants end with the player and its media as before.
use super::{Desktop, Tab, apart_at};
use crate::{
    platform,
    ui::{
        kit::{self, Button, Glyph},
        titlebar::plain_titlebar,
        window_placement::{self, Saved},
    },
};
use gpui::{
    App, AppContext, Context, FocusHandle, Render, SharedString, Subscription, WeakEntity, Window,
    WindowHandle, div, prelude::*, px,
};
use std::rc::Rc;

/// What a panel gets the first time it leaves.
pub(super) const SIZE: (f32, f32) = (420., 640.);
const MINIMUM: (f32, f32) = (320., 240.);

pub(in crate::ui) struct PanelWindow {
    player: WindowHandle<Desktop>,
    desktop: WeakEntity<Desktop>,
    tab: Rc<Tab>,
    focus: FocusHandle,
    dock: FocusHandle,
    _watch: [Subscription; 2],
}

impl PanelWindow {
    pub(super) fn open(
        player: WindowHandle<Desktop>,
        tab: Rc<Tab>,
        beside: Option<Saved>,
        cx: &mut Context<Desktop>,
    ) {
        let desktop = cx.weak_entity();
        let options = window_placement::panel(beside, SIZE, MINIMUM, cx);
        cx.defer(move |cx| {
            let Some(desktop) = desktop.upgrade().filter(|d| d.read(cx).has_panel(&tab)) else {
                return;
            };
            let (content, name) = (tab.clone(), desktop.read(cx).title_of(&tab));
            let task = cx.open_window(options, move |window, cx| {
                window.set_window_title(&name);
                cx.new(|cx| Self::new(player, desktop, content, window, cx))
            });
            cx.spawn(async move |cx| {
                let opened = task
                    .await
                    .ok()
                    .filter(|handle| handle.read_with(cx, |_, _| ()).is_ok());
                let kept = player
                    .update(cx, |view, _, cx| view.panel_window_opened(&tab, opened, cx))
                    .unwrap_or(false);
                if !kept && let Some(handle) = opened {
                    _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            })
            .detach();
        });
    }

    fn new(
        player: WindowHandle<Desktop>,
        desktop: gpui::Entity<Desktop>,
        tab: Rc<Tab>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let align = |desktop: &Desktop, window: &Window| {
            platform::window_placement::align_lights(
                window,
                desktop.appearance.tokens().titlebar_h.into(),
            );
        };
        align(desktop.read(cx), window);
        cx.observe_window_bounds(window, move |view, window, cx| {
            if let Some(owner) = view.desktop.upgrade() {
                align(owner.read(cx), window);
            }
        })
        .detach();
        let watch = [
            cx.observe_in(&desktop, window, move |view, desktop, window, cx| {
                if desktop.read(cx).has_panel(&view.tab) {
                    align(desktop.read(cx), window);
                    cx.notify();
                } else {
                    window.remove_window();
                }
            }),
            cx.observe_release_in(&desktop, window, |_, _, window, _| window.remove_window()),
        ];
        let weak = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            _ = weak.update(cx, |view, cx| view.leave(false, cx));
            true
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            player,
            desktop: desktop.downgrade(),
            tab,
            focus,
            dock: cx.focus_handle().tab_index(0).tab_stop(true),
            _watch: watch,
        }
    }

    fn leave(&self, open: bool, cx: &mut Context<Self>) {
        let (player, tab) = (self.player, self.tab.clone());
        cx.defer(move |cx| {
            _ = player.update(cx, |view, window, cx| {
                view.panel_back(&tab, open, window, cx);
            });
        });
    }
}

impl Desktop {
    fn title_of(&self, tab: &Tab) -> SharedString {
        self.tab_name(tab, self.appearance)
    }

    fn has_panel(&self, tab: &Rc<Tab>) -> bool {
        apart_at(&self.tools.apart, tab).is_some() && self.script_tabs().contains(tab)
    }
}

/// What every window of a panel says about the player that it goes with.
pub(in crate::ui) fn follows(title: &str, a: kit::Appearance) -> SharedString {
    if a.english() {
        format!("Following {title}").into()
    } else {
        format!("跟随 {title}").into()
    }
}

/// The button that brings a panel back from its own window.
pub(in crate::ui) const DOCK_GLYPH: Glyph = Glyph::PanelRight;
pub(in crate::ui) const DOCK_WORDS: (&str, &str) = ("放回右栏", "Put back in the column");

impl Render for PanelWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(desktop) = self
            .desktop
            .upgrade()
            .filter(|d| d.read(cx).has_panel(&self.tab))
        else {
            return div().into_any_element();
        };
        let (a, name, follows, body) = desktop.update(cx, |view, cx| {
            let a = view.workspace_appearance(cx);
            let following = (!view.title.is_empty()).then(|| follows(&view.title, a));
            let body = match self.tab.as_ref() {
                Tab::Script(key) => view.script_panel_body(key, cx),
                Tab::Files | Tab::Notes => None,
            };
            (a, view.tab_name(&self.tab, a), following, body)
        });
        let t = a.tokens();
        let label = a.label(DOCK_WORDS.0, DOCK_WORDS.1);
        let dock = Button::compact_icon("panel-dock", DOCK_GLYPH, label, t)
            .accessibility_id("panel-dock")
            .focus_handle(&self.dock)
            .tooltip(kit::tooltip_view(t, label, None))
            .on_activate(cx, |view, window, cx| {
                view.leave(true, cx);
                window.remove_window();
            });
        let buttons = div()
            .flex_none()
            .flex()
            .items_center()
            .pr(px(8.))
            .child(dock)
            .into_any_element();
        let weak = cx.weak_entity();
        let close = move |window: &mut Window, cx: &mut App| {
            _ = weak.update(cx, |view, cx| view.leave(false, cx));
            window.remove_window();
        };
        // Linux draws the bar above. The button gets a row of its own there.
        let bar = if platform::IS_MACOS || platform::DRAWS_CAPTION {
            plain_titlebar(name, follows, Some(buttons), a, window, close)
        } else {
            Some(
                div()
                    .id("panel-buttons")
                    .flex()
                    .items_center()
                    .flex_none()
                    .h(t.titlebar_h)
                    .pl(t.sp_3)
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(kit::ellipsis_text(follows.unwrap_or_default()).flex_1())
                    .child(buttons),
            )
        };
        div()
            .id("panel-window")
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(t.text_md)
            .font_family(SharedString::from(a.ui_font_name().to_owned()))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                let held = event.keystroke.modifiers;
                match event.keystroke.key.as_str() {
                    "tab" if held == gpui::Modifiers::default() => window.focus_next(cx),
                    "tab" if held == gpui::Modifiers::shift() => window.focus_prev(cx),
                    "w" if held == gpui::Modifiers::secondary_key(cx) => {
                        view.leave(false, cx);
                        window.remove_window();
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .children(bar)
            .child(div().flex_1().min_h_0().flex().flex_col().children(body))
            .into_any_element()
    }
}
