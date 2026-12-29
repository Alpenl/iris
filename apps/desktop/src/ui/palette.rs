//! A window-owned command surface. Focus handles identify mounted controls.
//! Search results never carry executable callbacks or saved player state.
mod bindings;
mod catalog;
mod dispatch;
mod files;
mod navigation;
mod prompt;
mod render;
mod route;

use super::{
    Desktop,
    input::{Purpose, SingleLine},
};
use catalog::{Candidate, Item, Page, results};
use gpui::{
    Context, Entity, FocusHandle, KeyDownEvent, ScrollHandle, Subscription, WeakFocusHandle,
    Window, prelude::*,
};
use iris_app::{Phase, shortcuts::Command};
use navigation::{Position, navigate};
use prompt::Prompt;
use route::Target;

pub(super) struct Palette {
    nav: Navigation,
    page: Page,
    field: Entity<SingleLine>,
    _watch: Subscription,
    query: String,
    invalid: bool,
    rows: Vec<Row>,
    scroll: ScrollHandle,
    back: FocusHandle,
    prompt: Option<Prompt>,
    status: Option<&'static str>,
}

struct Navigation {
    target: Target,
    prior: WeakFocusHandle,
    history: Vec<Bookmark>,
}

struct Bookmark {
    page: Page,
    query: String,
    focused: Option<Item>,
}

impl Bookmark {
    fn new(page: Page) -> Self {
        Self {
            page,
            query: String::new(),
            focused: None,
        }
    }
}

struct Row {
    result: Candidate,
    focus: FocusHandle,
}

impl Palette {
    fn location(&self, window: &Window) -> Bookmark {
        Bookmark {
            page: self.page,
            query: self.query.clone(),
            focused: self
                .rows
                .iter()
                .find(|row| row.focus.is_focused(window))
                .map(|row| row.result.item),
        }
    }

    fn matches(&self, view: &Desktop) -> bool {
        self.nav
            .target
            .current(view.command_owner(), view.shortcut_content())
            && view.player.phase() != Phase::Closed
            && !view.choosing
    }
}

impl Desktop {
    pub(super) fn begin_palette(
        &mut self,
        settings: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let page = if settings {
            Page::Settings
        } else {
            Page::Commands
        };
        self.start_palette(page, window, cx);
    }

    pub(super) fn begin_help(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_palette(Page::Guide, window, cx);
    }

    pub(super) fn edit_speed_binding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.start_palette(
            Page::Editor(self.shortcut_content(), Command::HoldSpeedBoost),
            window,
            cx,
        );
    }

    fn start_palette(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open() || self.choosing || self.player.phase() == Phase::Closed {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        self.photo.release(cx);
        self.shortcut_keys.clear();
        let nav = Navigation {
            target: self.command_target(),
            prior: window
                .focused(cx)
                .unwrap_or_else(|| self.focus.clone())
                .downgrade(),
            history: Vec::new(),
        };
        self.mount_palette(nav, Bookmark::new(page), window, cx);
    }

    fn mount_palette(
        &mut self,
        nav: Navigation,
        location: Bookmark,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Bookmark {
            page,
            query,
            focused,
        } = location;
        let field = cx.new(|cx| {
            let mut input = SingleLine::new(Purpose::Search, cx);
            input.draft.text = query.clone();
            let end = query.len();
            input.draft.set_selection(end..end);
            input
        });
        let watch = cx.observe_in(&field, window, Self::filter_palette);
        let rows = self.palette_rows(page, nav.target, &query, cx);
        let scroll = ScrollHandle::new();
        if let Some(index) = rows.iter().position(|row| Some(row.result.item) == focused) {
            scroll.scroll_to_item(index);
            window.focus(&rows[index].focus, cx);
        } else {
            window.focus(&field.read(cx).focus.clone(), cx);
        }
        self.palette = Some(Palette {
            nav,
            page,
            field,
            _watch: watch,
            query,
            invalid: false,
            rows,
            scroll,
            back: cx.focus_handle(),
            prompt: None,
            status: None,
        });
        cx.notify();
    }

    fn palette_rows(
        &self,
        page: Page,
        target: Target,
        query: &str,
        cx: &Context<Self>,
    ) -> Vec<Row> {
        results(page, target.content, &self.keymap, query, |cmd| {
            self.command_available(cmd, target.owner)
        })
        .into_iter()
        .map(|result| Row {
            result,
            focus: cx.focus_handle(),
        })
        .collect()
    }

    fn filter_palette(
        &mut self,
        field: Entity<SingleLine>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.palette else {
            return;
        };
        if panel.field.entity_id() != field.entity_id() || panel.prompt.is_some() {
            return;
        }
        let input = field.read(cx);
        let invalid = input.draft.mark.is_some() || input.draft.error.is_some();
        if panel.query == input.draft.text && panel.invalid == invalid {
            return;
        }
        let query = input.draft.text.clone();
        let focus = input.focus.clone();
        let return_focus = panel.rows.iter().any(|row| row.focus.is_focused(window));
        let rows = if invalid {
            Vec::new()
        } else {
            self.palette_rows(panel.page, panel.nav.target, &query, cx)
        };
        if let Some(panel) = self.palette.as_mut() {
            panel.query = query;
            panel.invalid = invalid;
            panel.rows = rows;
            panel.scroll = ScrollHandle::new();
            panel.status = None;
        }
        if return_focus {
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn palette_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.take() else {
            return;
        };
        let previous = panel.location(window);
        let mut nav = panel.nav;
        let next = if let Some(i) = nav.history.iter().position(|place| place.page == page) {
            let saved = nav.history.remove(i);
            nav.history.truncate(i);
            saved
        } else {
            nav.history.push(previous);
            Bookmark::new(page)
        };
        self.mount_palette(nav, next, window, cx);
    }

    fn back_palette(&mut self, origin: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.as_mut() else {
            return;
        };
        if panel.back != *origin || panel.prompt.is_some() {
            return;
        }
        if let Some(place) = panel.nav.history.pop()
            && let Some(previous) = self.palette.take()
        {
            self.mount_palette(previous.nav, place, window, cx);
        } else {
            self.dismiss_palette(window, cx);
        }
    }

    pub(super) fn dismiss_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = self.palette.take() else {
            return;
        };
        let prior = panel.nav.prior.upgrade().filter(|_| panel.matches(self));
        window.focus(prior.as_ref().unwrap_or(&self.focus), cx);
        cx.notify();
    }

    fn verify_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(panel) = &self.palette else {
            return false;
        };
        if panel.matches(self) {
            return true;
        }
        self.message = Some("播放内容已更换，请重新打开命令面板");
        self.dismiss_palette(window, cx);
        false
    }

    fn activate_row(&mut self, origin: &FocusHandle, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &self.palette else {
            return;
        };
        let Some(row) = panel.rows.iter().find(|row| row.focus == *origin) else {
            return;
        };
        let input = panel.field.read(cx);
        if panel.prompt.is_some()
            || input.draft.mark.is_some()
            || input.draft.error.is_some()
            || panel.query != input.draft.text
            || panel.invalid
        {
            return;
        }
        let owner = panel.nav.target.owner;
        let item = row.result.item;
        if !self.verify_palette(window, cx) {
            return;
        }
        match item {
            Item::Page(page) => self.palette_page(page, window, cx),
            Item::Run(Command::OpenSettings) => self.palette_page(Page::Settings, window, cx),
            Item::Import(scope) => self.pick_keymap(scope, false, window, cx),
            Item::Export(scope) => self.pick_keymap(scope, true, window, cx),
            Item::Scheme(_) | Item::Record { .. } | Item::Disable | Item::Reset => {
                self.edit_keymap(item, window, cx)
            }
            Item::Run(command) => {
                self.dismiss_palette(window, cx);
                if !self.execute_command(command, owner, window, cx) {
                    self.message = Some("此命令当前不可用");
                    cx.notify();
                }
            }
            Item::Audio => {
                self.dismiss_palette(window, cx);
                self.show_audio(window, cx);
            }
            Item::Speed => {
                self.dismiss_palette(window, cx);
                self.show_speed(owner, window, cx);
            }
            Item::Feedback => {
                self.dismiss_palette(window, cx);
                self.begin_feedback(window, cx);
            }
            Item::Plugins => {
                self.dismiss_palette(window, cx);
                self.begin_plugins(window, cx);
            }
        }
    }

    pub(super) fn palette_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.palette else {
            return;
        };
        if panel.prompt.is_some() {
            self.prompt_key(event, window, cx);
            return;
        }
        let field = panel.field.read(cx);
        if field.draft.mark.is_some() {
            return;
        }
        let key = &event.keystroke;
        let mods = key.modifiers;
        if mods.platform || mods.control || mods.alt {
            return;
        }
        let search = field.focus.clone();
        let at = panel
            .rows
            .iter()
            .position(|row| row.focus.is_focused(window))
            .map(Position::Row)
            .unwrap_or_else(|| {
                if panel.back.is_focused(window) {
                    Position::Close
                } else {
                    Position::Search
                }
            });
        match key.key.as_str() {
            "escape" if !event.is_held => self.back_palette(&panel.back.clone(), window, cx),
            "enter" if search.is_focused(window) => {
                if !event.is_held
                    && !mods.shift
                    && let Some(first) = panel.rows.first()
                {
                    self.activate_row(&first.focus.clone(), window, cx);
                }
            }
            _ => {
                let Some(next) = navigate(at, panel.rows.len(), &key.key, mods.shift) else {
                    return;
                };
                let focus = match next {
                    Position::Search => &search,
                    Position::Row(i) => {
                        panel.scroll.scroll_to_item(i);
                        &panel.rows[i].focus
                    }
                    Position::Close => &panel.back,
                };
                window.focus(focus, cx);
                cx.notify();
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}
