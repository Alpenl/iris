//! Settings uses GPUI's tab map and built-in Enter/Space activation. Regions
//! and rows are non-stop anchors, so focusing one never invokes its children.
use super::SettingsWindow;
use gpui::{AnyElement, Context, Div, KeyDownEvent, Modifiers, Window, div, prelude::*};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Region {
    Search,
    Categories,
    Page,
}

impl Region {
    fn order(searching: bool) -> [Self; 3] {
        if searching {
            [Self::Search, Self::Page, Self::Categories]
        } else {
            [Self::Search, Self::Categories, Self::Page]
        }
    }

    pub(super) fn index(self, searching: bool) -> isize {
        Self::order(searching)
            .iter()
            .position(|region| *region == self)
            .unwrap() as isize
    }

    fn next(current: Option<Self>, reverse: bool, searching: bool) -> Self {
        let order = Self::order(searching);
        let index = current.map(|region| region.index(searching) as usize);
        order[match (index, reverse) {
            (Some(index), true) => (index + order.len() - 1) % order.len(),
            (Some(index), false) => (index + 1) % order.len(),
            (None, true) => order.len() - 1,
            (None, false) => 0,
        }]
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Navigation {
    InputMethod,
    Tab,
    Region,
    Search,
}

fn navigation(
    event: &KeyDownEvent,
    composing: bool,
    recording: bool,
    secondary: Modifiers,
) -> Option<Navigation> {
    if composing || event.prefer_character_input {
        return Some(Navigation::InputMethod);
    }
    let key = &event.keystroke;
    let m = key.modifiers;
    if key.key == "f" && !recording && m == secondary {
        return Some(Navigation::Search);
    }
    if m.alt || m.platform || m.control {
        return None;
    }
    match key.key.as_str() {
        "tab" => Some(Navigation::Tab),
        "f6" => Some(Navigation::Region),
        _ => None,
    }
}

impl SettingsWindow {
    pub(super) fn navigate(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let composing = self
            .focused_input(window, cx)
            .is_some_and(|field| field.draft.mark.is_some());
        let Some(action) = navigation(
            event,
            composing,
            self.recording_shortcut.is_some(),
            Modifiers::secondary_key(cx),
        ) else {
            return false;
        };
        if action == Navigation::InputMethod {
            // Return to the platform without preventing the candidate action.
            return true;
        }
        self.recording_shortcut = None;
        let reverse = event.keystroke.modifiers.shift;
        match action {
            Navigation::Tab if reverse => window.focus_prev(cx),
            Navigation::Tab => window.focus_next(cx),
            Navigation::Region if !event.is_held => self.move_region(reverse, window, cx),
            Navigation::Search if !event.is_held => self.search.update(cx, |field, cx| {
                window.focus(&field.focus, cx);
                field.draft.set_selection(0..field.draft.text.len());
                window.notify_text_selection_changed(&field.focus);
                cx.notify();
            }),
            _ => {}
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
        true
    }

    fn move_region(&self, reverse: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut current = if self.focus.is_focused(window) {
            None
        } else if self.page_focus.contains_focused(window, cx) {
            Some(Region::Page)
        } else if self.categories_focus.contains_focused(window, cx) {
            Some(Region::Categories)
        } else {
            Some(Region::Search)
        };
        // An empty result list has no enabled controls. Skip it in both
        // directions without wrapping back to the control that sent F6.
        loop {
            let next = Region::next(current, reverse, !self.query.trim().is_empty());
            let anchor = match next {
                Region::Search => {
                    window.focus(&self.search.read(cx).focus.clone(), cx);
                    return;
                }
                Region::Categories => &self.categories_focus,
                Region::Page => &self.page_focus,
            };
            window.focus(anchor, cx);
            window.focus_next(cx);
            if anchor.contains_focused(window, cx) {
                return;
            }
            current = Some(next);
        }
    }

    pub(super) fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.focused(cx).is_some() {
            return;
        }
        // Inline confirmation replaces the original button with Cancel and
        // Confirm. Enter its row again, with Cancel first.
        if let Some(anchor) = window.focus_lost_restore_target(cx) {
            window.focus(&anchor, cx);
            window.focus_next(cx);
        } else {
            window.focus(&self.search.read(cx).focus.clone(), cx);
        }
    }

    pub(super) fn focus_rows(
        &mut self,
        items: Vec<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Div> {
        self.row_focus
            .resize_with(items.len(), || cx.focus_handle());
        let focused = window.focused(cx).map(|handle| handle.downgrade());
        if self.last_focus != focused {
            self.last_focus = focused;
            if let Some(index) = self
                .row_focus
                .iter()
                .position(|row| row.contains_focused(window, cx))
            {
                self.scroll.scroll_to_item(index);
            }
        }
        // The selected page must paint before its controls enter the tab map.
        // A subsequent user focus change always supersedes the search jump.
        if let Some(slot) = self.focus_after_jump.take()
            && let Some(row) = self.row_focus.get(slot).cloned()
        {
            cx.on_next_frame(window, move |view, window, cx| {
                if view.page_focus.is_focused(window) && row.is_rendered(window) {
                    window.focus(&row, cx);
                    window.focus_next(cx);
                }
            });
        }
        items
            .into_iter()
            .zip(&self.row_focus)
            .map(|(item, row)| {
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .flex_col()
                    .track_focus(row)
                    .child(item)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn f6_tracks_visual_order_and_search_results_in_both_directions() {
        use Region::*;
        for (searching, order) in [
            (false, [Search, Categories, Page]),
            (true, [Search, Page, Categories]),
        ] {
            assert_eq!(Region::next(None, false, searching), Search);
            assert_eq!(Region::next(None, true, searching), order[2]);
            for i in 0..3 {
                assert_eq!(
                    Region::next(Some(order[i]), false, searching),
                    order[(i + 1) % 3]
                );
                assert_eq!(
                    Region::next(Some(order[i]), true, searching),
                    order[(i + 2) % 3]
                );
            }
        }
    }

    #[test]
    fn navigation_wins_over_the_recorder_and_the_input_method_wins_over_both() {
        let secondary = Modifiers {
            control: true,
            ..Default::default()
        };
        for (key, action) in [
            ("tab", Navigation::Tab),
            ("shift-tab", Navigation::Tab),
            ("f6", Navigation::Region),
            ("shift-f6", Navigation::Region),
            ("ctrl-f", Navigation::Search),
        ] {
            let mut event = KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert_eq!(
                navigation(&event, true, true, secondary),
                Some(Navigation::InputMethod)
            );
            if key == "ctrl-f" {
                assert_eq!(navigation(&event, false, true, secondary), None);
            } else {
                assert_eq!(
                    navigation(&event, false, true, secondary).as_ref(),
                    Some(&action)
                );
            }
            assert_eq!(navigation(&event, false, false, secondary), Some(action));
            event.prefer_character_input = true;
            assert_eq!(
                navigation(&event, false, false, secondary),
                Some(Navigation::InputMethod)
            );
        }
        for key in ["enter", "space", "alt-f6", "ctrl-tab", "shift-down", "a"] {
            let event = KeyDownEvent {
                keystroke: gpui::Keystroke::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            assert_eq!(navigation(&event, false, false, secondary), None, "{key}");
        }
    }
}
