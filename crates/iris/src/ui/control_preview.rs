//! Window-local kit examples for isolated IRIS_CONTROL sessions. Only the
//! preview root is mounted while open, with no workspace action bindings.

mod examples;
mod protocol;

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
};

use gpui::{App, Bounds, Context, FocusHandle, KeyDownEvent, Pixels, ScrollHandle, Window};
use iris_core::{locale::UiLocale, settings::UiSize};

use super::{WindowShell, nav::ListCursor};
use crate::theme::ThemeTokens;

const FIELD: &str = "devtools:control-preview:draft";
const AREA: &str = "devtools:control-preview:area";
const TAB_KEYS: &[&str] = &[
    "root",
    "primary",
    "selected",
    "disabled",
    "busy_button",
    "icon",
    "zoom_out",
    "fit",
    "zoom_in",
    "submit",
    "menu",
    "copy_swap",
];
const ITEMS: [&str; 3] = ["item_0", "item_1", "item_2"];

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Page {
    #[default]
    Buttons,
    Forms,
    Input,
    Feedback,
    Content,
}

impl Page {
    fn name(self) -> &'static str {
        match self {
            Self::Buttons => "buttons",
            Self::Forms => "forms",
            Self::Input => "input",
            Self::Feedback => "feedback",
            Self::Content => "content",
        }
    }
}

#[derive(Default)]
struct Samples {
    zoom_steps: i8,
    submitted: usize,
    valid: bool,
    busy: bool,
    icon: bool,
    toggle: bool,
    checkbox: bool,
    row: bool,
    segment: usize,
    locked: bool,
    copy_fail: bool,
    copy_reversed: bool,
    choice: usize,
    counts: BTreeMap<&'static str, usize>,
}

impl Samples {
    fn zoom(&self) -> i32 {
        100 + 25 * i32::from(self.zoom_steps)
    }

    fn can_submit(&self) -> bool {
        self.valid && !self.busy
    }

    fn count(&self, id: &str) -> usize {
        self.counts.get(id).copied().unwrap_or_default()
    }

    fn record(&mut self, id: &'static str) {
        *self.counts.entry(id).or_default() += 1;
    }

    fn press(&mut self, id: &'static str) {
        // Count listener delivery before the model guard, so an accidentally
        // clickable disabled button is visible to the real-window checks.
        self.record(id);
        match id {
            "icon" => self.icon = !self.icon,
            "zoom_out" if self.zoom_steps > -2 => self.zoom_steps -= 1,
            "zoom_in" if self.zoom_steps < 2 => self.zoom_steps += 1,
            "fit" => self.zoom_steps = 0,
            "submit" if self.can_submit() => self.submitted += 1,
            "copy_swap" => self.copy_reversed = !self.copy_reversed,
            _ => {}
        }
    }

    fn change(&mut self, id: &'static str, value: bool) {
        self.record(id);
        match id {
            "valid" => self.valid = value,
            "busy" => self.busy = value,
            "locked" => self.locked = value,
            "toggle" if !self.locked => self.toggle = value,
            "checkbox" if !self.locked => self.checkbox = value,
            "row" => self.row = value,
            "copy_fail" => self.copy_fail = value,
            _ => {}
        }
    }
}

struct Menu {
    origin: FocusHandle,
    index: usize,
}

pub(super) struct Preview {
    page: Page,
    theme: &'static str,
    locale: UiLocale,
    size: UiSize,
    samples: Samples,
    root_focus: FocusHandle,
    menu_focus: FocusHandle,
    menu: Option<Menu>,
    scroll: ScrollHandle,
    menu_scroll: ScrollHandle,
    bounds: Rc<RefCell<BTreeMap<&'static str, Bounds<Pixels>>>>,
    copied: [Rc<Cell<bool>>; 2],
    copy_session: u64,
}

impl Preview {
    fn new(cx: &mut Context<WindowShell>) -> Self {
        Self {
            page: Page::Buttons,
            theme: "graphite",
            locale: UiLocale::ZhHans,
            size: UiSize::Standard,
            samples: Samples::default(),
            root_focus: cx.focus_handle(),
            menu_focus: cx.focus_handle(),
            menu: None,
            scroll: ScrollHandle::new(),
            menu_scroll: ScrollHandle::new(),
            bounds: Default::default(),
            copied: Default::default(),
            copy_session: 0,
        }
    }

    pub(super) fn tokens(&self) -> ThemeTokens {
        ThemeTokens::resolve_scaled(self.theme, None, self.size)
    }

    pub(super) fn field_visible(&self, key: &str) -> bool {
        (key == FIELD && self.page == Page::Input) || (key == AREA && self.page == Page::Content)
    }

    pub(super) fn claim_field(&mut self, key: &str) -> bool {
        if !self.field_visible(key) {
            return false;
        }
        // A direct click owns focus now. Do not restore the old menu trigger.
        self.menu = None;
        self.invalidate();
        true
    }

    fn invalidate(&self) {
        self.bounds.borrow_mut().clear();
        for probe in &self.copied {
            probe.set(false);
        }
    }

    pub(super) fn record(&mut self, id: &'static str) {
        self.samples.record(id);
        self.invalidate();
    }

    fn dismiss_menu(&mut self, window: &mut Window, cx: &mut App) {
        let Some(menu) = self.menu.take() else { return };
        if self.menu_focus.is_focused(window) {
            menu.origin.focus(window, cx);
        }
        self.invalidate();
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut App) {
        self.record(ITEMS[index]);
        if self.menu.is_some() {
            self.samples.choice = index;
            self.dismiss_menu(window, cx);
        }
    }
}

impl WindowShell {
    fn leave_preview_field(&mut self) {
        for key in [FIELD, AREA] {
            if self.text_inputs.active_form_key.as_deref() == Some(key) {
                self.text_inputs.active_form_key = None;
                self.text_inputs.reset_text_interaction();
            }
            if let Some(field) = self.text_inputs.form_fields.get_mut(key) {
                field.marked_range = None;
            }
        }
    }

    fn preview_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.control_preview.is_none() {
            return;
        }
        self.leave_preview_field();
        if let Some(preview) = &mut self.control_preview {
            preview.menu = None;
            preview.page = page;
            preview.scroll.set_offset(Default::default());
            preview.root_focus.focus(window, cx);
            preview.invalidate();
            self.notify_ui(cx);
        }
    }

    fn reset_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(preview) = &mut self.control_preview {
            preview.samples = Samples::default();
            // A reset starts a new example even if the page stays mounted.
            preview.copy_session = preview.copy_session.wrapping_add(1);
            let page = preview.page;
            // Remove the entire edit history, including undo and IME state.
            self.text_inputs.form_fields.remove(FIELD);
            self.text_inputs.form_fields.remove(AREA);
            self.preview_page(page, window, cx);
        }
    }

    fn close_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.control_preview.take().is_some() {
            self.leave_preview_field();
            self.text_inputs.form_fields.remove(FIELD);
            self.text_inputs.form_fields.remove(AREA);
            self.focus.focus(window, cx);
            self.notify_ui(cx);
            eprintln!("[iris/control] preview-ended");
        }
    }

    fn preview_press(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(preview) = &mut self.control_preview else {
            return;
        };
        if id == "menu" {
            preview.samples.record(id);
            if preview.menu.is_some() {
                preview.dismiss_menu(window, cx);
            } else {
                let origin = window
                    .focused(cx)
                    .filter(|f| f.tab_stop)
                    .unwrap_or_else(|| preview.root_focus.clone());
                preview.menu = Some(Menu {
                    origin,
                    index: preview.samples.choice,
                });
                preview.menu_focus.focus(window, cx);
                preview.scroll.scroll_to_bottom();
                preview.menu_scroll.scroll_to_item(preview.samples.choice);
            }
        } else {
            preview.samples.press(id);
        }
        preview.invalidate();
        self.notify_ui(cx);
    }

    fn preview_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let mods = event.keystroke.modifiers;
        let field = self.text_inputs.form_focus.is_focused(window);
        if mods.platform
            || mods.control
            || mods.alt
            || (field
                && self
                    .text_inputs
                    .active_form_key
                    .as_deref()
                    .and_then(|key| self.text_inputs.form_fields.get(key))
                    .is_some_and(|f| f.marked_range.is_some()))
        {
            return;
        }
        let Some(preview) = &mut self.control_preview else {
            return;
        };
        let key = event.keystroke.key.as_str();
        match key {
            "escape" if preview.menu.is_some() => preview.dismiss_menu(window, cx),
            "escape" | "enter" if field => {
                preview.root_focus.focus(window, cx);
                self.leave_preview_field();
            }
            "escape" => self.close_preview(window, cx),
            "tab" => {
                preview.dismiss_menu(window, cx);
                if mods.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                if let Some(focus) = window.focused(cx)
                    && let Some(id) = TAB_KEYS.get(focus.tab_index as usize)
                    && let Some(rect) = preview.bounds.borrow().get(id)
                {
                    let view = preview.scroll.bounds();
                    let mut offset = preview.scroll.offset();
                    if rect.top() < view.top() {
                        offset.y += view.top() - rect.top();
                    } else if rect.bottom() > view.bottom() {
                        offset.y += view.bottom() - rect.bottom();
                    }
                    preview.scroll.set_offset(offset);
                }
                preview.invalidate();
            }
            "up" | "down" => {
                let Some(menu) = &mut preview.menu else {
                    return;
                };
                let step = if key == "down" { 1 } else { -1 };
                if let Some(index) = ListCursor::move_by(Some(menu.index), step, ITEMS.len()) {
                    menu.index = index;
                    preview.menu_scroll.scroll_to_item(index);
                    preview.invalidate();
                }
            }
            // GPUI activates focused buttons at key-up. Leave ordinary text
            // input alone so the platform handler can still deliver it.
            "enter" | "space" if !field => {}
            _ => return,
        }
        cx.stop_propagation();
        self.notify_ui(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::Samples;

    #[test]
    fn stale_events_are_observable_but_cannot_bypass_preview_guards() {
        let mut samples = Samples::default();
        for _ in 0..3 {
            samples.press("zoom_in");
        }
        assert_eq!((samples.zoom(), samples.count("zoom_in")), (150, 3));
        samples.press("fit");
        assert_eq!(samples.zoom(), 100);
        for _ in 0..3 {
            samples.press("zoom_out");
        }
        assert_eq!((samples.zoom(), samples.count("zoom_out")), (50, 3));

        samples.press("submit");
        samples.change("valid", true);
        samples.change("busy", true);
        samples.press("submit");
        assert_eq!(samples.submitted, 0);
        samples.change("busy", false);
        samples.press("submit");
        assert_eq!((samples.submitted, samples.count("submit")), (1, 3));

        samples.change("toggle", true);
        samples.change("locked", true);
        samples.change("toggle", false);
        samples.change("checkbox", true);
        assert!(samples.toggle && !samples.checkbox);
        assert_eq!((samples.count("toggle"), samples.count("checkbox")), (2, 1));
        samples.change("locked", false);
        samples.change("checkbox", true);
        assert!(samples.checkbox);
    }
}
