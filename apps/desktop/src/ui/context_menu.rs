//! Reusable positioned context menu with keyboard navigation and viewport clamping.
//! Imports only `kit` and `gpui` so stage, queue and file menus share one surface
//! without introducing module cycles.
use super::kit::{self, Appearance, Glyph, IconSize, ThemeTokens, icons};
use gpui::{AnyElement, App, MouseButton, SharedString, Window, div, prelude::*, px};

const MENU_WIDTH: f32 = 228.;
const MENU_MARGIN: f32 = 8.;
const SEPARATOR_H: f32 = 9.;
const MENU_PAD: f32 = 4.;
const CHECK_GUTTER: f32 = 18.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum MenuEntry {
    Action {
        id: &'static str,
        label: SharedString,
        shortcut: Option<SharedString>,
        enabled: bool,
    },
    Toggle {
        id: &'static str,
        label: SharedString,
        shortcut: Option<SharedString>,
        checked: bool,
        enabled: bool,
    },
    Separator,
}

impl MenuEntry {
    pub(in crate::ui) fn action(id: &'static str, label: impl Into<SharedString>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            shortcut: None,
            enabled: true,
        }
    }

    pub(in crate::ui) fn toggle(
        id: &'static str,
        label: impl Into<SharedString>,
        checked: bool,
    ) -> Self {
        Self::Toggle {
            id,
            label: label.into(),
            shortcut: None,
            checked,
            enabled: true,
        }
    }

    pub(in crate::ui) fn shortcut(mut self, hint: impl Into<SharedString>) -> Self {
        match &mut self {
            Self::Action { shortcut, .. } | Self::Toggle { shortcut, .. } => {
                *shortcut = Some(hint.into());
            }
            Self::Separator => {}
        }
        self
    }

    pub(in crate::ui) fn enabled(mut self, value: bool) -> Self {
        match &mut self {
            Self::Action { enabled, .. } | Self::Toggle { enabled, .. } => {
                *enabled = value;
            }
            Self::Separator => {}
        }
        self
    }

    pub(in crate::ui) fn id(&self) -> Option<&'static str> {
        match self {
            Self::Action { id, .. } | Self::Toggle { id, .. } => Some(id),
            Self::Separator => None,
        }
    }

    pub(in crate::ui) fn selectable(&self) -> bool {
        matches!(
            self,
            Self::Action { enabled: true, .. } | Self::Toggle { enabled: true, .. }
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum ContextMenuKey {
    Moved,
    Activate(&'static str),
    Dismiss,
    Ignore,
}

#[derive(Clone, Debug)]
pub(in crate::ui) struct ContextMenuState<T> {
    pub origin: [f32; 2],
    pub entries: Vec<MenuEntry>,
    pub selected: Option<usize>,
    pub target: T,
}

impl<T> ContextMenuState<T> {
    pub(in crate::ui) fn new(origin: [f32; 2], entries: Vec<MenuEntry>, target: T) -> Self {
        Self {
            origin,
            entries,
            selected: None,
            target,
        }
    }

    pub(in crate::ui) fn handle_key(&mut self, key: &str) -> ContextMenuKey {
        match key {
            "escape" => ContextMenuKey::Dismiss,
            "enter" | "space" => {
                let target = self
                    .selected
                    .and_then(|i| self.entries.get(i))
                    .filter(|entry| entry.selectable())
                    .and_then(MenuEntry::id);
                match target {
                    Some(id) => ContextMenuKey::Activate(id),
                    None => ContextMenuKey::Ignore,
                }
            }
            "up" | "down" | "home" | "end" => {
                let next = move_selection(&self.entries, self.selected, key);
                if next != self.selected {
                    self.selected = next;
                    ContextMenuKey::Moved
                } else {
                    ContextMenuKey::Ignore
                }
            }
            _ => ContextMenuKey::Ignore,
        }
    }
}

pub(in crate::ui) fn move_selection(
    entries: &[MenuEntry],
    selected: Option<usize>,
    key: &str,
) -> Option<usize> {
    let selectable: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| entry.selectable().then_some(i))
        .collect();
    if selectable.is_empty() {
        return None;
    }
    match key {
        "home" => selectable.first().copied(),
        "end" => selectable.last().copied(),
        "down" => match selected.and_then(|cur| selectable.iter().position(|&i| i == cur)) {
            Some(pos) => Some(selectable[(pos + 1) % selectable.len()]),
            None => selectable.first().copied(),
        },
        "up" => match selected.and_then(|cur| selectable.iter().position(|&i| i == cur)) {
            Some(pos) => Some(selectable[(pos + selectable.len() - 1) % selectable.len()]),
            None => selectable.last().copied(),
        },
        _ => selected,
    }
}

pub(in crate::ui) fn estimate_height(entries: &[MenuEntry], t: ThemeTokens) -> f32 {
    let row_h = f32::from(t.row_h);
    let body: f32 = entries
        .iter()
        .map(|entry| match entry {
            MenuEntry::Separator => SEPARATOR_H,
            MenuEntry::Action { .. } | MenuEntry::Toggle { .. } => row_h,
        })
        .sum();
    body + MENU_PAD * 2. + 2.
}

pub(in crate::ui) fn clamp_position(
    origin: [f32; 2],
    menu_size: [f32; 2],
    viewport: [f32; 2],
    margin: f32,
) -> [f32; 2] {
    let clamp_axis = |pos: f32, size: f32, view: f32| {
        let safe_view = if view.is_finite() { view.max(0.) } else { 0. };
        let safe_pos = if pos.is_finite() { pos } else { margin };
        let max_pos = (safe_view - size - margin).max(margin);
        safe_pos.clamp(margin, max_pos)
    };
    [
        clamp_axis(origin[0], menu_size[0], viewport[0]),
        clamp_axis(origin[1], menu_size[1], viewport[1]),
    ]
}

#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn render_context_menu(
    id: &'static str,
    origin: [f32; 2],
    entries: &[MenuEntry],
    selected: Option<usize>,
    a: Appearance,
    viewport: [f32; 2],
    on_select: impl Fn(&'static str, &mut Window, &mut App) + Clone + 'static,
    on_dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static,
) -> AnyElement {
    let t = a.tokens();
    let scale = t.ui_scale.max(1.0);
    let width = (MENU_WIDTH * scale).round();
    let max_h = (viewport[1] - MENU_MARGIN * 2.).max(f32::from(t.row_h) + 8.);
    let height = estimate_height(entries, t).min(max_h);
    let [left, top] = clamp_position(origin, [width, height], viewport, MENU_MARGIN);

    let items: Vec<AnyElement> = entries
        .iter()
        .enumerate()
        .map(|(index, entry)| match entry {
            MenuEntry::Separator => kit::menu_divider(t).into_any_element(),
            MenuEntry::Action {
                id: entry_id,
                label,
                shortcut,
                enabled,
            } => {
                let active = *enabled && selected == Some(index);
                let ink = if !enabled { t.text_faint } else { t.text };
                let on_select = on_select.clone();
                let entry_id = *entry_id;
                div()
                    .id((id, index))
                    .accessibility_id(entry_id)
                    .min_h(t.row_h)
                    .w_full()
                    .flex_none()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.r_sm)
                    .text_size(t.text_sm)
                    .text_color(ink)
                    .when(active, |el| el.bg(t.selected))
                    .when(*enabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(if active { t.selected } else { t.hover }))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                on_select(entry_id, window, cx);
                                cx.stop_propagation();
                            })
                    })
                    .when(!enabled, |el| el.opacity(0.55))
                    .child(div().w(px(CHECK_GUTTER - 6.)).flex_none())
                    .child(kit::ellipsis_text(label.clone()).flex_1().min_w_0())
                    .when_some(shortcut.clone(), |el, hint| {
                        el.child(
                            div()
                                .flex_none()
                                .font_family(a.mono())
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .whitespace_nowrap()
                                .child(hint),
                        )
                    })
                    .into_any_element()
            }
            MenuEntry::Toggle {
                id: entry_id,
                label,
                shortcut,
                checked,
                enabled,
            } => {
                let active = *enabled && selected == Some(index);
                let ink = if !enabled { t.text_faint } else { t.text };
                let on_select = on_select.clone();
                let entry_id = *entry_id;
                div()
                    .id((id, index))
                    .accessibility_id(entry_id)
                    .aria_selected(*checked)
                    .min_h(t.row_h)
                    .w_full()
                    .flex_none()
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .rounded(t.r_sm)
                    .text_size(t.text_sm)
                    .text_color(ink)
                    .when(active, |el| el.bg(t.selected))
                    .when(*enabled, |el| {
                        el.cursor_pointer()
                            .hover(move |s| s.bg(if active { t.selected } else { t.hover }))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                on_select(entry_id, window, cx);
                                cx.stop_propagation();
                            })
                    })
                    .when(!enabled, |el| el.opacity(0.55))
                    .child(
                        div()
                            .w(px(CHECK_GUTTER - 6.))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(*checked, |el| {
                                el.child(icons::render(Glyph::Check, IconSize::Sm, t.accent, t))
                            }),
                    )
                    .child(kit::ellipsis_text(label.clone()).flex_1().min_w_0())
                    .when_some(shortcut.clone(), |el, hint| {
                        el.child(
                            div()
                                .flex_none()
                                .font_family(a.mono())
                                .text_size(t.text_xs)
                                .text_color(t.text_dim)
                                .whitespace_nowrap()
                                .child(hint),
                        )
                    })
                    .into_any_element()
            }
        })
        .collect();

    div()
        .id(id)
        .absolute()
        .inset_0()
        .child(kit::menu_backdrop(
            SharedString::from(format!("{id}-backdrop")),
            on_dismiss,
        ))
        .child(
            div()
                .id(SharedString::from(format!("{id}-panel")))
                .occlude()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(width))
                .max_h(px(max_h))
                .overflow_y_scroll()
                .p(px(MENU_PAD))
                .flex()
                .flex_col()
                .rounded(t.r_md)
                .bg(t.surface_raised)
                .border_1()
                .border_color(t.line_strong)
                .shadow(t.popover_shadow())
                .font_family(a.font())
                .text_size(t.text_sm)
                .text_color(t.text)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .children(items),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_keeps_menu_inside_viewport_and_handles_oversized_bounds() {
        assert_eq!(
            clamp_position([100., 80.], [220., 180.], [800., 600.], 8.),
            [100., 80.]
        );
        assert_eq!(
            clamp_position([790., 590.], [220., 180.], [800., 600.], 8.),
            [572., 412.]
        );
        assert_eq!(
            clamp_position([-20., f32::NAN], [220., 180.], [200., 150.], 8.),
            [8., 8.]
        );
    }

    #[test]
    fn keyboard_navigation_skips_separators_labels_and_disabled_items() {
        let entries = vec![
            MenuEntry::Separator,
            MenuEntry::action("a", "First"),
            MenuEntry::Separator,
            MenuEntry::action("b", "Disabled").enabled(false),
            MenuEntry::toggle("c", "Second", true),
        ];
        let mut state = ContextMenuState::new([0., 0.], entries, ());
        assert_eq!(state.handle_key("enter"), ContextMenuKey::Ignore);
        assert_eq!(state.handle_key("down"), ContextMenuKey::Moved);
        assert_eq!(state.selected, Some(1));
        assert_eq!(state.handle_key("down"), ContextMenuKey::Moved);
        assert_eq!(state.selected, Some(4));
        assert_eq!(state.handle_key("down"), ContextMenuKey::Moved);
        assert_eq!(state.selected, Some(1));
        assert_eq!(state.handle_key("up"), ContextMenuKey::Moved);
        assert_eq!(state.selected, Some(4));
        assert_eq!(state.handle_key("enter"), ContextMenuKey::Activate("c"));
        assert_eq!(state.handle_key("home"), ContextMenuKey::Moved);
        assert_eq!(state.selected, Some(1));
        assert_eq!(state.handle_key("end"), ContextMenuKey::Moved);
        assert_eq!(state.selected, Some(4));
        assert_eq!(state.handle_key("escape"), ContextMenuKey::Dismiss);
    }

    #[test]
    fn estimate_height_matches_entry_kinds() {
        let t = Appearance::default().tokens();
        let h = estimate_height(
            &[
                MenuEntry::action("a", "One"),
                MenuEntry::Separator,
                MenuEntry::toggle("b", "Two", false),
            ],
            t,
        );
        let expected = f32::from(t.row_h) * 2. + SEPARATOR_H + MENU_PAD * 2. + 2.;
        assert!((h - expected).abs() < 0.01);
    }
}
