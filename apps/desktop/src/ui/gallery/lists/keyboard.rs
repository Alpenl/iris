use super::*;

impl Desktop {
    pub(super) fn select_playlist_row(
        &mut self,
        mount: &Mount,
        index: usize,
        node: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_enabled() {
            return;
        }
        let Some(view) = self.gallery.lists.view.as_mut() else {
            return;
        };
        if view.pending.is_some()
            || view.name.is_some()
            || !view.mount.same(mount)
            || index >= view.count()
            || !mount.contains(index)
            || mount.option_node(index) != node
        {
            return;
        }
        view.cursor = index;
        view.status = "";
        view.controls(cx);
        window.focus(&view.focus, cx);
        cx.notify();
    }

    pub(super) fn move_playlist_cursor(
        &mut self,
        mount: &Mount,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery_enabled() {
            return;
        }
        let Some(view) = self.gallery.lists.view.as_mut() else {
            return;
        };
        if view.pending.is_some() || view.name.is_some() || !view.mount.same(mount) {
            return;
        }
        let height = view
            .scroll
            .0
            .borrow()
            .base_handle
            .bounds()
            .size
            .height
            .into();
        if let Some(index) = state::destination(view.cursor, view.count(), height, ROW_HEIGHT, key)
        {
            view.cursor = index;
            view.status = "";
            view.controls(cx);
            view.reveal();
            window.focus(&view.focus, cx);
            cx.notify();
        }
    }

    pub(in crate::ui::gallery) fn playlist_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self.gallery.lists.view.as_ref() else {
            return false;
        };
        let focused = view.focused(window);
        let field = view.name.is_some() && view.focus.is_focused(window);
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if field
            && view
                .name
                .as_ref()
                .is_some_and(|name| name.read(cx).draft.mark.is_some())
        {
            // The input method owns Enter, Escape and navigation while marked.
            return true;
        }
        if mods.control || mods.platform || mods.alt || key == "tab" {
            return field && key != "tab";
        }
        if key == "f6" {
            if !event.is_held {
                if focused {
                    self.restore_gallery_focus(
                        self.gallery
                            .panel
                            .as_ref()
                            .and_then(|p| p.previous.as_ref()),
                        window,
                        cx,
                    );
                } else {
                    window.focus(&view.focus, cx);
                }
            }
        } else if !focused {
            return self.gallery.trigger.is_focused(window) && matches!(key, "enter" | "space");
        } else if key == "escape" {
            if !event.is_held {
                self.list_action(Button::Back, window, cx);
            }
        } else if !view.focus.is_focused(window) {
            // The button's single GPUI activation path owns Enter and Space.
            return matches!(key, "enter" | "space" | "left" | "right" | "up" | "down");
        } else if key == "enter" {
            if !event.is_held && view.pending.is_none() {
                let action = if field {
                    Button::Create
                } else if matches!(view.page, Page::Catalog(_)) {
                    Button::Open
                } else {
                    Button::Play
                };
                self.list_action(action, window, cx);
            }
        } else if field {
            return true;
        } else if matches!(key, "home" | "end" | "up" | "down" | "pageup" | "pagedown") {
            self.move_playlist_cursor(&view.mount.clone(), key, window, cx);
        } else if !matches!(key, "space" | "left" | "right") {
            return false;
        }
        window.prevent_default();
        cx.stop_propagation();
        true
    }
}
