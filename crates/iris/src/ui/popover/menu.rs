//! One ordered list per popover: the rows a user sees are the rows the keyboard walks.

use std::rc::Rc;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, Stateful, StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_app::UiLocale;

use super::{PopoverAction, PopoverSelection};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::kit::form::{StepAvailability, reset_link, segmented, stepper_for, toggle};
use crate::ui::kit::list_row::{sync_menu_rows, virtual_scroll_indicator, with_kb_focus_ring};
use crate::ui::kit::{IconSize, ellipsis_text, hbetween, icon, vstack};
use crate::ui::nav::ListCursor;
use crate::ui::state::PopoverKind;
use crate::ui::views::model_listener;

pub(super) const PAD_X: f32 = 12.;
const ROW_H: f32 = 36.;
const SUB_ROW_H: f32 = 32.;
const ROW_GAP: f32 = 10.;
/// Rows revealed by a line above them step in under its label.
pub(super) const INDENT: f32 = 14.;
pub(super) const ICON_INDENT: f32 = 24.;

/// Popover heights follow the interface size, but never shrink below the drawn design.
pub(super) fn scaled(value: f32, t: ThemeTokens) -> gpui::Pixels {
    px((value * t.ui_scale.max(1.)).round())
}

type BlockFn = Rc<dyn Fn(&Entity<WindowShell>, ThemeTokens, &App) -> AnyElement>;
type RowFn = Rc<dyn Fn(RowState, &Entity<WindowShell>, ThemeTokens, &App) -> AnyElement>;

pub(super) struct RowState {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    pub(super) focused: bool,
}

#[derive(Clone)]
pub(super) enum RowTail {
    Shortcut(Option<SharedString>),
    /// The current value; `Some(open)` when the row opens in place, `None` when it leads to
    /// another panel.
    Value {
        value: SharedString,
        open: Option<bool>,
    },
    Choice {
        meta: Option<SharedString>,
        selected: bool,
    },
    Switch {
        on: bool,
        note: Option<SharedString>,
    },
    Clear {
        value: SharedString,
        verb: &'static str,
    },
    More {
        changed: Option<SharedString>,
        open: bool,
    },
    Back,
}

#[derive(Clone)]
pub(super) struct MenuRow {
    pub(super) id: SharedString,
    pub(super) icon: Option<Icon>,
    pub(super) indent: f32,
    pub(super) tail: RowTail,
}

pub(super) struct GridCell {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    pub(super) selected: bool,
}

#[derive(Clone)]
pub(super) enum Look {
    Row(MenuRow),
    Custom(RowFn),
}

pub(super) enum MenuNode {
    Block(BlockFn),
    Row {
        label: SharedString,
        action: PopoverAction,
        look: Look,
    },
    Grid(&'static str, Vec<GridCell>),
}

impl MenuNode {
    pub(super) fn row(row: MenuRow, label: impl Into<SharedString>, action: PopoverAction) -> Self {
        Self::Row {
            label: label.into(),
            action,
            look: Look::Row(row),
        }
    }

    pub(super) fn action(
        id: impl Into<SharedString>,
        glyph: Icon,
        label: impl Into<SharedString>,
        shortcut: Option<SharedString>,
        action: PopoverAction,
    ) -> Self {
        Self::row(
            MenuRow {
                id: id.into(),
                icon: Some(glyph),
                indent: 0.,
                tail: RowTail::Shortcut(shortcut),
            },
            label,
            action,
        )
    }

    pub(super) fn value(
        id: impl Into<SharedString>,
        glyph: Option<Icon>,
        label: impl Into<SharedString>,
        value: impl Into<SharedString>,
        open: Option<bool>,
        action: PopoverAction,
    ) -> Self {
        Self::row(
            MenuRow {
                id: id.into(),
                icon: glyph,
                indent: 0.,
                tail: RowTail::Value {
                    value: value.into(),
                    open,
                },
            },
            label,
            action,
        )
    }

    pub(super) fn choice(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        meta: Option<SharedString>,
        selected: bool,
        indent: f32,
        action: PopoverAction,
    ) -> Self {
        Self::row(
            MenuRow {
                id: id.into(),
                icon: None,
                indent,
                tail: RowTail::Choice { meta, selected },
            },
            label,
            action,
        )
    }

    pub(super) fn switch(
        id: &'static str,
        label: &'static str,
        note: Option<SharedString>,
        on: bool,
        action: PopoverAction,
    ) -> Self {
        Self::row(
            MenuRow {
                id: id.into(),
                icon: None,
                indent: 0.,
                tail: RowTail::Switch { on, note },
            },
            label,
            action,
        )
    }

    pub(super) fn custom(
        label: impl Into<SharedString>,
        action: PopoverAction,
        render: impl Fn(RowState, &Entity<WindowShell>, ThemeTokens, &App) -> AnyElement + 'static,
    ) -> Self {
        Self::Row {
            label: label.into(),
            action,
            look: Look::Custom(Rc::new(render)),
        }
    }

    pub(super) fn block(
        render: impl Fn(&Entity<WindowShell>, ThemeTokens, &App) -> AnyElement + 'static,
    ) -> Self {
        Self::Block(Rc::new(render))
    }

    pub(super) fn divider() -> Self {
        Self::block(|_, t, _| {
            div()
                .w_full()
                .flex_none()
                .px(px(PAD_X))
                .py(px(6.))
                .child(div().w_full().h(px(1.)).bg(t.line))
                .into_any_element()
        })
    }

    pub(super) fn note(text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self::block(move |_, t, _| {
            div()
                .w_full()
                .flex_none()
                .px(px(PAD_X))
                .pt(px(6.))
                .pb(px(8.))
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(text.clone())
                .into_any_element()
        })
    }

    /// A labelled segmented choice. `reset` is offered only while something differs from default.
    pub(super) fn segments<T: Copy + PartialEq + 'static>(
        id: &'static str,
        title: &'static str,
        options: Vec<(&'static str, T)>,
        current: T,
        reset: Option<(
            &'static str,
            fn(&mut WindowShell, &mut Context<WindowShell>),
        )>,
        apply: impl Fn(&mut WindowShell, T, &mut Context<WindowShell>) + Copy + 'static,
    ) -> Self {
        Self::block(move |model, t, _| {
            vstack(4.)
                .w_full()
                .flex_none()
                .px(px(PAD_X))
                .pt(px(6.))
                .pb(px(8.))
                .child(
                    hbetween(8.)
                        .w_full()
                        .min_h(t.control_h_sm)
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(title)
                        .when_some(reset, |d, (label, run)| {
                            d.child(reset_link(
                                (id, 99usize),
                                label,
                                t,
                                model_listener(model, move |this, _, _, cx| run(this, cx)),
                            ))
                        }),
                )
                .child(
                    segmented(
                        id,
                        &options,
                        current,
                        t,
                        model,
                        move |this, value, _, cx| {
                            apply(this, value, cx);
                        },
                    )
                    .w_full(),
                )
                .into_any_element()
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn stepper<T: PartialOrd + Copy + 'static>(
        id: &'static str,
        label: &'static str,
        display: impl Into<SharedString>,
        (value, min, max): (T, T, T),
        changed: bool,
        loc: UiLocale,
        step: impl Fn(&mut WindowShell, isize, &mut Context<WindowShell>) + Copy + 'static,
        reset: impl Fn(&mut WindowShell, &mut Context<WindowShell>) + Copy + 'static,
    ) -> Self {
        let display = display.into();
        Self::block(move |model, t, cx| {
            let nudge = |direction: isize| {
                model_listener(model, move |this: &mut WindowShell, _, _, cx| {
                    step(this, direction, cx);
                    this.notify_ui(cx);
                })
            };
            hbetween(8.)
                .w_full()
                .flex_none()
                .min_h(scaled(SUB_ROW_H, t))
                .px(px(PAD_X))
                .child(
                    ellipsis_text(label)
                        .flex_1()
                        .text_size(t.text_md)
                        .text_color(if changed { t.text } else { t.text_muted }),
                )
                .child(stepper_for(
                    id,
                    display.clone(),
                    StepAvailability::between(value, min, max),
                    changed,
                    loc,
                    t,
                    cx,
                    nudge(-1),
                    nudge(1),
                    model_listener(model, move |this, _, _, cx| {
                        reset(this, cx);
                        this.notify_ui(cx);
                    }),
                ))
                .into_any_element()
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PopoverEntry {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    /// Index of the list item that holds this entry, for scrolling it into view.
    pub(super) node: usize,
}

pub(super) struct PopoverModel(pub(super) Vec<MenuNode>);

impl PopoverModel {
    pub(super) fn rows(&self) -> impl Iterator<Item = (&SharedString, &PopoverAction, usize)> {
        self.0.iter().enumerate().flat_map(|(ix, node)| {
            let (row, cells) = match node {
                MenuNode::Block(_) => (None, &[][..]),
                MenuNode::Row { label, action, .. } => (Some((label, action, ix)), &[][..]),
                MenuNode::Grid(_, cells) => (None, cells.as_slice()),
            };
            row.into_iter().chain(
                cells
                    .iter()
                    .map(move |cell| (&cell.label, &cell.action, ix)),
            )
        })
    }

    pub(super) fn entry_at(&self, index: usize) -> Option<PopoverEntry> {
        // Pick by reference first so skipped actions are never cloned.
        let (label, action, node) = self.rows().nth(index)?;
        Some(PopoverEntry {
            label: label.clone(),
            action: action.clone(),
            node,
        })
    }

    pub(super) fn entry_count(&self) -> usize {
        self.rows().count()
    }

    pub(super) fn selected_index(&self, selected: &PopoverSelection) -> Option<usize> {
        self.rows()
            .position(|(label, action, _)| selected.matches(label, action))
    }

    pub(super) fn focused_index(&self, m: &WindowShell) -> Option<usize> {
        self.selected_index(m.live_popover_selection()?)
    }

    pub(super) fn render(
        self,
        model: &Entity<WindowShell>,
        t: ThemeTokens,
        cx: &App,
    ) -> AnyElement {
        let m = model.read(cx);
        let focused = ListCursor::clamp(self.focused_index(m), self.entry_count());
        let focused_node = focused
            .and_then(|ix| self.rows().nth(ix))
            .map(|(.., node)| node);
        // The first entry of every node, so a visible row knows its place in the keyboard order.
        let first_entry: Vec<usize> = self
            .0
            .iter()
            .scan(0, |next, node| {
                let first = *next;
                *next += match node {
                    MenuNode::Block(_) => 0,
                    MenuNode::Row { .. } => 1,
                    MenuNode::Grid(_, cells) => cells.len(),
                };
                Some(first)
            })
            .collect();
        let scroll = m.overlays.popover_rows.clone();
        sync_menu_rows(&scroll, self.0.len(), focused_node, scaled(ROW_H, t));
        let shell = model.clone();
        // Only visible rows are built, so a film with hundreds of chapters stays cheap to open.
        let list = gpui::list(scroll.clone(), move |ix, _, cx| {
            let Some(node) = self.0.get(ix) else {
                return div().into_any_element();
            };
            let first = first_entry[ix];
            match node {
                MenuNode::Block(render) => render(&shell, t, cx),
                MenuNode::Row {
                    label,
                    action,
                    look,
                } => {
                    let state = RowState {
                        label: label.clone(),
                        action: action.clone(),
                        focused: focused == Some(first),
                    };
                    match look {
                        Look::Row(row) => render_row(row.clone(), state, &shell, t, cx),
                        Look::Custom(render) => render(state, &shell, t, cx),
                    }
                }
                MenuNode::Grid(id, cells) => render_grid(
                    id,
                    cells,
                    focused.and_then(|ix| ix.checked_sub(first)),
                    &shell,
                    t,
                    cx,
                ),
            }
        })
        // The popover only sets a maximum height, so the list has to report its own.
        .with_sizing_behavior(gpui::ListSizingBehavior::Infer)
        .w_full()
        .min_h_0();
        div()
            .relative()
            .w_full()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(list)
            .child(virtual_scroll_indicator(scroll, t))
            .into_any_element()
    }
}

fn render_grid(
    id: &'static str,
    cells: &[GridCell],
    focused: Option<usize>,
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    div()
        .w_full()
        .flex_none()
        .px(px(PAD_X))
        .pt(px(6.))
        .pb(px(8.))
        .flex()
        .gap(px(4.))
        .children(cells.iter().enumerate().map(|(ix, cell)| {
            let action = cell.action.clone();
            with_kb_focus_ring(
                clickable(div().id((id, ix)), t)
                    .flex_1()
                    .h(scaled(28., t))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(ThemeFonts::of(cx).mono)
                    .text_size(t.text_sm)
                    .text_color(if cell.selected { t.text } else { t.text_muted })
                    .when(cell.selected, |d| d.bg(t.selected))
                    .child(cell.label.clone()),
                focused == Some(ix),
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_popover_action(action.clone(), w, cx);
            }))
        }))
        .into_any_element()
}

fn clickable(row: Stateful<gpui::Div>, t: ThemeTokens) -> Stateful<gpui::Div> {
    row.cursor_pointer()
        .hover(move |s| s.bg(t.hover))
        .active(move |s| s.bg(t.selected))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Shared geometry, hover, focus ring and click for any popover row.
pub(super) fn row_shell(
    id: SharedString,
    height: f32,
    indent: f32,
    state: &RowState,
    model: &Entity<WindowShell>,
    t: ThemeTokens,
) -> Stateful<gpui::Div> {
    let action = state.action.clone();
    with_kb_focus_ring(
        clickable(div().id(id), t)
            .w_full()
            .flex_none()
            .min_h(scaled(height, t))
            .pl(px(PAD_X + indent))
            .pr(px(PAD_X))
            .flex()
            .items_center()
            .gap(px(ROW_GAP))
            .text_size(t.text_md),
        state.focused,
        t,
    )
    .on_click(model_listener(model, move |this, _, w, cx| {
        this.execute_popover_action(action.clone(), w, cx);
    }))
}

fn chevron(open: bool, t: ThemeTokens) -> gpui::Div {
    div()
        .flex_none()
        .w(px(8.))
        .text_color(t.text_faint)
        .child(if open { "⌄" } else { "›" })
}

fn render_row(
    row: MenuRow,
    state: RowState,
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let mono = ThemeFonts::of(cx).mono;
    let height = match &row.tail {
        RowTail::Switch { .. } => ROW_H,
        _ => SUB_ROW_H,
    };
    let text_color = match &row.tail {
        RowTail::More { .. } | RowTail::Back => t.text_muted,
        RowTail::Choice { selected, .. } if !selected => t.text_muted,
        _ => t.text,
    };
    let base = row_shell(row.id, height, row.indent, &state, model, t)
        .text_color(text_color)
        // Preserve the control bar's secondary clicks inside More.
        .when(
            matches!(
                state.action,
                PopoverAction::OpenPopover(PopoverKind::Speed | PopoverKind::PhotoZoom)
            ),
            |row| {
                let zoom = matches!(
                    state.action,
                    PopoverAction::OpenPopover(PopoverKind::PhotoZoom)
                );
                row.on_mouse_down(
                    MouseButton::Right,
                    model_listener(model, move |this, _, _, cx| {
                        if zoom {
                            this.fit_image(cx);
                        } else {
                            this.reset_speed(cx);
                        }
                        this.notify_ui(cx);
                        cx.stop_propagation();
                    }),
                )
            },
        );
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let slot = match state.action {
        PopoverAction::OpenPopover(kind) => Some(model.read(cx).chrome.probes.popover_slot(kind)),
        PopoverAction::ToggleSection(super::PopoverSection::Chapters) => {
            Some(model.read(cx).chrome.probes.chapters_menu.clone())
        }
        _ => None,
    };
    // Record the actual visible opener, including submenus inside a scrolling list.
    #[cfg(any(debug_assertions, feature = "devtools"))]
    let base = if let Some(slot) = slot {
        base.relative().child(
            gpui::canvas(
                move |bounds, window, _| {
                    let clipped = bounds.intersect(&window.content_mask().bounds);
                    slot.set(
                        (clipped.size.width > px(0.) && clipped.size.height > px(0.))
                            .then_some(clipped),
                    );
                },
                |_, _, _, _| {},
            )
            .absolute()
            .inset_0()
            .size_full(),
        )
    } else {
        base
    };
    let base = if matches!(row.tail, RowTail::Back) {
        base.child(div().flex_none().text_color(t.text_faint).child("‹"))
    } else {
        base.when_some(row.icon, |d, glyph| {
            d.child(icon(glyph, IconSize::Sm, t.text_dim, t))
        })
    };
    let label = ellipsis_text(state.label.clone()).flex_1();
    match row.tail {
        RowTail::Shortcut(shortcut) => base.child(label).when_some(shortcut, |d, key| {
            d.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(key),
            )
        }),
        RowTail::Value { value, open } => base
            .child(label)
            .child(
                ellipsis_text(value)
                    .flex_none()
                    .max_w(gpui::relative(0.55))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted),
            )
            .child(chevron(open == Some(true), t)),
        RowTail::Choice { meta, selected } => base
            .when(selected, |d| d.bg(t.selected))
            .child(label)
            .when_some(meta.filter(|meta| !meta.is_empty()), |d, meta| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(meta),
                )
            })
            .when(selected, |d| {
                d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
            }),
        RowTail::Switch { on, note } => {
            let action = state.action.clone();
            base.child(
                vstack(1.)
                    .flex_1()
                    .min_w_0()
                    .child(ellipsis_text(state.label.clone()))
                    .when_some(note, |d, note| {
                        d.child(
                            ellipsis_text(note)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint),
                        )
                    }),
            )
            .child(toggle(
                "popover-switch",
                on,
                t,
                None,
                model_listener(model, move |this, _, w, cx| {
                    this.execute_popover_action(action.clone(), w, cx);
                }),
            ))
        }
        RowTail::Clear { value, verb } => base
            .child(label)
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono)
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(value),
            )
            .child(
                div()
                    .flex_none()
                    .text_size(t.text_sm)
                    .text_color(t.text_dim)
                    .child(verb),
            ),
        RowTail::More { changed, open } => base
            .child(label)
            .when_some(changed, |d, changed| {
                d.child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(t.text_faint)
                        .child(changed),
                )
            })
            .child(chevron(open, t)),
        RowTail::Back => base.child(label),
    }
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{GridCell, MenuNode, PopoverModel};
    use crate::ui::popover::{PopoverAction, PopoverSelection};

    #[test]
    fn keyboard_entries_follow_the_drawn_rows_and_remember_their_list_item() {
        let speed = |value| GridCell {
            label: format!("{value}×").into(),
            action: PopoverAction::SetSpeed(value),
            selected: false,
        };
        let track = |id: i64| {
            MenuNode::choice(
                "t",
                "same",
                None,
                false,
                0.,
                PopoverAction::SelectSubtitle(id),
            )
        };
        let model = PopoverModel(vec![
            MenuNode::divider(),
            track(1),
            MenuNode::Grid("speeds", vec![speed(1.), speed(2.)]),
            MenuNode::divider(),
            track(2),
        ]);
        let nodes: Vec<_> = model.rows().map(|(.., node)| node).collect();
        assert_eq!(nodes, [1, 2, 2, 4]);
        assert_eq!(model.entry_count(), 4);
        assert_eq!(
            model.entry_at(2).unwrap().action,
            PopoverAction::SetSpeed(2.)
        );
        assert!(model.entry_at(4).is_none());
        // Two rows may read the same; the selection still names one of them.
        let selected = PopoverSelection {
            generation: 0,
            label: "same".into(),
            action: PopoverAction::SelectSubtitle(2),
        };
        assert_eq!(model.selected_index(&selected), Some(3));
    }
}
