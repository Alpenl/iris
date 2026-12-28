//! Action buttons share one final decision for pointer, keyboard and visual feedback.

use gpui::{
    AnyElement, AnyView, App, ClickEvent, Div, ElementId, FontWeight, InteractiveElement,
    IntoElement, MouseButton, MouseDownEvent, ParentElement, Rgba, SharedString, Stateful,
    StatefulInteractiveElement, StyleRefinement, Styled, Svg, Window, div, prelude::FluentBuilder,
    px,
};

use super::{IconSize, icon, tip_in};
use crate::assets::Icon;
use crate::theme::{SPACE_MD, SPACE_SM, ThemeFonts, ThemeTokens};

/// Group name registered by every ghost button so its icon brightens on hover.
const GHOST: &str = "ghost";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum ButtonVariant {
    Primary,
    Secondary,
    Danger,
    Chip,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui) enum ButtonSize {
    Xs,
    Sm,
    Md,
}

enum Face {
    Framed(ButtonVariant),
    Ghost {
        glyph: Option<Icon>,
        size: IconSize,
    },
    Surface {
        hover: Option<Box<StyleRefinement>>,
        active: Option<Box<StyleRefinement>>,
    },
}

/// The only public way to attach an action consumes the button and seals the result.
/// Player controls leave focus with their owner unless a tab group opts in.
pub(in crate::ui) struct Button {
    base: Stateful<Div>,
    face: Face,
    theme: ThemeTokens,
    selected: bool,
    accent_when_selected: bool,
    disabled: bool,
    busy: bool,
    tab_index: Option<isize>,
}

// Expose layout and decoration for measured rows and custom content, never
// InteractiveElement: callers cannot add handlers after a disabled decision.
impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        self.base.style()
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.base.extend(elements);
    }
}

impl FluentBuilder for Button {}

impl Button {
    fn new(base: Stateful<Div>, face: Face, theme: ThemeTokens) -> Self {
        Self {
            base,
            face,
            theme,
            selected: false,
            accent_when_selected: false,
            disabled: false,
            busy: false,
            tab_index: None,
        }
    }

    pub(in crate::ui) fn text(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
        size: ButtonSize,
        t: ThemeTokens,
    ) -> Self {
        Self::new(
            framed_base(id, variant, size, t).child(label.into()),
            Face::Framed(variant),
            t,
        )
    }

    /// Custom content such as a title-bar pill or a full-width load action.
    /// Only styles are customizable. Event registration stays in resolve.
    pub(in crate::ui) fn surface(
        id: impl Into<ElementId>,
        hover: Option<StyleRefinement>,
        active: Option<StyleRefinement>,
        t: ThemeTokens,
    ) -> Self {
        Self::new(
            div().id(id),
            Face::Surface {
                hover: hover.map(Box::new),
                active: active.map(Box::new),
            },
            t,
        )
    }

    pub(in crate::ui) fn ghost(id: impl Into<ElementId>, t: ThemeTokens) -> Self {
        Self::glyph(id, None, false, t)
    }

    fn glyph(id: impl Into<ElementId>, glyph: Option<Icon>, compact: bool, t: ThemeTokens) -> Self {
        let (height, size) = if compact {
            (t.control_h_sm, IconSize::Sm)
        } else {
            (t.control_h_md, IconSize::Md)
        };
        Self::new(
            div()
                .id(id)
                .h(height)
                .min_w(height)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(t.radius_sm)
                .text_color(t.text_dim),
            Face::Ghost { glyph, size },
            t,
        )
    }

    pub(in crate::ui) fn icon(id: impl Into<ElementId>, glyph: Icon, t: ThemeTokens) -> Self {
        Self::glyph(id, Some(glyph), false, t)
    }

    pub(in crate::ui) fn compact_icon(
        id: impl Into<ElementId>,
        glyph: Icon,
        t: ThemeTokens,
    ) -> Self {
        Self::glyph(id, Some(glyph), true, t)
    }

    pub(in crate::ui) fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.base = self.base.role(gpui::Role::Button).aria_label(label);
        self
    }

    pub(in crate::ui) fn aria_expanded(mut self, expanded: bool) -> Self {
        self.base = self.base.aria_expanded(expanded);
        self
    }

    pub(in crate::ui) fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub(in crate::ui) fn accent_when_selected(mut self, accent: bool) -> Self {
        self.accent_when_selected = accent;
        self
    }

    pub(in crate::ui) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub(in crate::ui) fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }

    #[cfg(any(test, debug_assertions, feature = "devtools"))]
    pub(in crate::ui) fn tab_index(mut self, index: isize) -> Self {
        self.tab_index = Some(index);
        self
    }

    /// Keep title-bar isolation even when a modal blocks the action.
    pub(in crate::ui) fn stop_mouse_down(mut self, button: MouseButton) -> Self {
        self.base = self
            .base
            .on_mouse_down(button, |_, _, cx| cx.stop_propagation());
        self
    }

    pub(in crate::ui) fn tooltip(
        mut self,
        build: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        self.base = self.base.tooltip(build);
        self
    }

    pub(in crate::ui) fn disabled_with_tip(
        self,
        disabled: bool,
        reason: impl Into<SharedString>,
        normal: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        if disabled {
            let t = self.theme;
            self.disabled(true).tooltip(tip_in(t, reason, None))
        } else {
            self.tooltip(normal)
        }
    }

    pub(in crate::ui) fn busy_with_tip(self, busy: bool, reason: impl Into<SharedString>) -> Self {
        let t = self.theme;
        self.busy(busy)
            .when(busy, |d| d.tooltip(tip_in(t, reason, None)))
    }

    /// Popups open on press to anchor to the pointer position.
    pub(in crate::ui) fn on_left_down(
        self,
        press: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, press) = self.resolve(press);
        base.when_some(press, |d, press| d.on_mouse_down(MouseButton::Left, press))
            .into_any_element()
    }

    /// A disabled secondary action must not activate its surrounding list row.
    pub(in crate::ui) fn on_click_in_row(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (mut base, click) = self.resolve(click);
        // The disabled row still has an isolation listener. GPUI retains its
        // mouse-down by ID, so it must not arm a newly enabled action.
        if click.is_none()
            && let Some(id) = base.interactivity().element_id.as_mut()
        {
            *id = super::stable_element_id("disabled-row-action", &*id);
        }
        bind_in_row(base, click).into_any_element()
    }

    /// GPUI maps Enter and Space to on_click for a focused element. Gate that
    /// listener and the optional right mouse action together, before registration.
    pub(in crate::ui) fn on_click(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, click) = self.resolve(click);
        base.when_some(click, |d, click| d.on_click(click))
            .into_any_element()
    }

    pub(in crate::ui) fn on_click_and_right_down(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        right: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, actions) = self.resolve((click, right));
        base.when_some(actions, |d, (click, right)| {
            d.on_click(click).on_mouse_down(MouseButton::Right, right)
        })
        .into_any_element()
    }

    fn interaction(&self) -> (bool, Option<(isize, bool)>) {
        let enabled = !self.disabled && !self.busy;
        (enabled, self.tab_index.map(|index| (index, enabled)))
    }

    fn resolve<A>(self, actions: A) -> (Stateful<Div>, Option<A>) {
        let t = self.theme;
        let (enabled, tab_stop) = self.interaction();
        let selected = self.selected;
        let base = match self.face {
            Face::Framed(variant) => {
                // An explicit tab stop lets GPUI focus the button on press.
                // Other framed actions retain their owner's focus and isolation.
                let base = self
                    .base
                    .when(!enabled || tab_stop.is_none(), |d| {
                        d.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    })
                    .when(selected, |d| d.bg(t.selected).text_color(t.text));
                let base = base.when(selected && variant == ButtonVariant::Chip, |d| {
                    d.border_color(t.accent)
                });
                match variant {
                    _ if !enabled => base,
                    ButtonVariant::Chip => base
                        .hover(|s| s.bg(t.hover).text_color(t.text))
                        .active(|s| s.bg(t.selected)),
                    ButtonVariant::Primary => {
                        base.hover(|s| s.opacity(0.9)).active(|s| s.opacity(0.8))
                    }
                    ButtonVariant::Secondary => base
                        .when(!selected, |d| d.hover(|s| s.bg(t.hover).text_color(t.text)))
                        .active(|s| s.bg(t.selected)),
                    ButtonVariant::Danger => base
                        .hover(|s| s.bg(t.danger).text_color(t.window_bg))
                        .active(|s| s.opacity(0.8)),
                }
            }
            Face::Surface { hover, active } => {
                self.base
                    .when(selected, |d| d.bg(t.selected))
                    .when(enabled, |d| {
                        d.when_some(hover, |d, style| d.group(GHOST).hover(|_| *style))
                            .when_some(active, |d, style| d.active(|_| *style))
                    })
            }
            Face::Ghost { glyph, size } => {
                let color = if selected && self.accent_when_selected {
                    t.accent
                } else if selected {
                    t.text
                } else {
                    t.text_dim
                };
                self.base
                    .when(selected, |d| d.bg(t.selected).text_color(color))
                    .when(enabled, |d| d.group(GHOST).active(|s| s.bg(t.selected)))
                    .when(enabled && !selected, |d| {
                        d.hover(|s| s.bg(t.hover).text_color(t.text))
                    })
                    .when_some(glyph, |d, glyph| {
                        d.child(
                            icon(glyph, size, color, t).when(enabled && !selected, |svg| {
                                svg.group_hover(GHOST, |s| s.text_color(t.text))
                            }),
                        )
                    })
            }
        };
        // Keep an already focused element in its group so the next Tab can
        // advance from it. A disabled element must never acquire focus on press.
        let base = base.when_some(tab_stop, |d, (index, stop)| {
            let d = d.tab_index(index).tab_stop(stop);
            if stop {
                d.focus(|s| s.border_1().border_color(t.text))
            } else {
                d.on_any_mouse_down(|_, w, _| w.prevent_default())
            }
        });
        resolve_action(base, enabled, actions)
    }
}

pub(super) fn resolve_action<A>(
    base: Stateful<Div>,
    enabled: bool,
    action: A,
) -> (Stateful<Div>, Option<A>) {
    if enabled {
        (base.cursor_pointer(), Some(action))
    } else {
        (base.opacity(0.45).cursor_default(), None)
    }
}

/// Even a disabled control must isolate clicks from its enclosing row.
pub(super) fn bind_in_row(
    base: Stateful<Div>,
    click: Option<impl Fn(&ClickEvent, &mut Window, &mut App) + 'static>,
) -> Stateful<Div> {
    match click {
        Some(click) => base.on_click(move |ev, w, cx| {
            cx.stop_propagation();
            click(ev, w, cx);
        }),
        None => base.on_click(|_, _, cx| cx.stop_propagation()),
    }
}

pub(in crate::ui) fn icon_on_ghost(glyph: Icon, color: Rgba, t: ThemeTokens) -> Svg {
    icon(glyph, IconSize::Md, color, t).group_hover(GHOST, move |s| s.text_color(t.text))
}

/// Ghost button labelled in monospace (`1:1`, `1.00×`).
pub(in crate::ui) fn text_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    t: ThemeTokens,
    cx: &App,
) -> Button {
    Button::ghost(id, t)
        .px(px(6.))
        .font_family(ThemeFonts::of(cx).mono)
        .text_size(t.text_sm)
        .whitespace_nowrap()
        .child(label.into())
}

fn framed_base(
    id: impl Into<ElementId>,
    variant: ButtonVariant,
    size: ButtonSize,
    t: ThemeTokens,
) -> Stateful<Div> {
    let (h, pad_x, text_sz) = match size {
        ButtonSize::Xs => (
            px((f32::from(t.control_h_sm) - 2.).max(20.)),
            px(7.),
            t.text_xs,
        ),
        ButtonSize::Sm => (t.control_h_sm, px(SPACE_SM), t.text_sm),
        ButtonSize::Md => (t.control_h_md, px(SPACE_MD), t.text_md),
    };
    let radius = match size {
        ButtonSize::Xs | ButtonSize::Sm => t.radius_sm,
        ButtonSize::Md => t.radius_md,
    };
    let base = div()
        .id(id)
        .h(h)
        .px(pad_x)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(6.))
        .rounded(radius)
        .text_size(text_sz)
        .whitespace_nowrap();
    match variant {
        ButtonVariant::Primary => base
            .border_1()
            .bg(t.accent)
            .border_color(t.accent)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.accent_text),
        ButtonVariant::Secondary | ButtonVariant::Chip => base
            .when(variant == ButtonVariant::Chip, |d| d.gap(px(5.)))
            .border_1()
            .bg(t.panel)
            .border_color(t.line_strong)
            .text_color(t.text_muted),
        ButtonVariant::Danger => base
            .border_1()
            .bg(t.window_bg)
            .border_color(t.danger)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.danger),
    }
}

/// Framed medium action button (`primary = true` fills with `t.accent`).
pub(in crate::ui) fn bordered_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    t: ThemeTokens,
) -> Button {
    Button::text(
        id,
        label,
        if primary {
            ButtonVariant::Primary
        } else {
            ButtonVariant::Secondary
        },
        ButtonSize::Md,
        t,
    )
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{CursorStyle, InteractiveElement, Styled};
    use iris_core::settings::UiSize;

    use super::{Button, ButtonSize, ButtonVariant};
    use crate::ui::kit::form::chip_button;
    use crate::{assets::Icon, theme::ThemeTokens};

    fn exercise_actions(make: impl Fn() -> Button) {
        let clicks = Cell::new(0);
        let right_downs = Cell::new(0);
        assert_eq!(make().interaction().1, None);

        // Drive the callbacks returned by the same finalizer that binds GPUI's
        // mouse and keyboard listeners, including recovery on the same ID.
        for (disabled, busy) in [(true, false), (true, true), (false, true), (false, false)] {
            let button = make().tab_index(3).disabled(disabled).busy(busy);
            let enabled = !(disabled || busy);
            assert_eq!(button.interaction().1, Some((3, enabled)));
            let (mut base, actions) = button.resolve((
                || clicks.set(clicks.get() + 1),
                || right_downs.set(right_downs.get() + 1),
            ));
            if let Some((click, right_down)) = actions {
                click();
                right_down();
            }
            assert_eq!(clicks.get(), usize::from(enabled));
            assert_eq!(right_downs.get(), usize::from(enabled));
            if enabled {
                assert_eq!(base.style().mouse_cursor, Some(CursorStyle::PointingHand));
                assert!(base.style().opacity.is_none());
            } else {
                assert_eq!(base.style().mouse_cursor, Some(CursorStyle::Arrow));
                assert_eq!(base.style().opacity, Some(0.45));
                // GPUI debug-asserts if a hover style was already registered.
                let _ = base.hover(|s| s.opacity(0.45));
            }
        }
    }

    #[test]
    fn all_faces_drop_actions_and_skip_tab_until_enabled_again() {
        let t = ThemeTokens::default();
        for variant in [
            ButtonVariant::Primary,
            ButtonVariant::Secondary,
            ButtonVariant::Danger,
        ] {
            for size in [ButtonSize::Xs, ButtonSize::Sm, ButtonSize::Md] {
                exercise_actions(|| Button::text("submit", "Submit", variant, size, t));
            }
        }
        exercise_actions(|| chip_button("chip", "Checked", true, t));
        exercise_actions(|| Button::ghost("custom", t));
        exercise_actions(|| {
            Button::surface(
                "row",
                Some(gpui::StyleRefinement::default().bg(t.hover)),
                Some(gpui::StyleRefinement::default().bg(t.selected)),
                t,
            )
            .selected(true)
        });
        exercise_actions(|| Button::icon("fit", Icon::Fit, t).selected(true));
        exercise_actions(|| Button::compact_icon("settings", Icon::Settings, t));
    }

    #[test]
    fn labeled_buttons_expose_their_role_and_expanded_state() {
        for open in [false, true] {
            let (root, _) = chip_button("more", "Details", open, ThemeTokens::default())
                .aria_label("Plugin details")
                .aria_expanded(open)
                .resolve(());
            let role = gpui::Element::a11y_role(&root).unwrap();
            let mut node = accesskit::Node::new(role);
            gpui::Element::write_a11y_info(&root, &mut node);
            assert_eq!(role, gpui::Role::Button);
            assert_eq!(node.label(), Some("Plugin details"));
            assert_eq!(node.is_expanded(), Some(open));
        }
    }

    #[test]
    fn final_elements_keep_tooltip_but_no_disabled_or_busy_listeners() {
        let t = ThemeTokens::default();
        // Count ownership in the actual element. A registered no-op listener
        // that only checks its flag when invoked would retain these captures.
        for (disabled, busy) in [(true, false), (false, true), (false, false)] {
            let calls = Rc::new(Cell::new(0));
            let tip = Rc::new(Cell::new(0));
            let click = calls.clone();
            let right_down = calls.clone();
            let normal = calls.clone();
            let hint = tip.clone();
            let _icon = Button::icon("loop", Icon::Repeat, t)
                .tooltip(move |w, cx| {
                    hint.set(hint.get() + 1);
                    super::tip_in(t, "Loop", None)(w, cx)
                })
                .busy(busy)
                .disabled(disabled)
                .on_click_and_right_down(
                    move |_, _, _| click.set(click.get() + 1),
                    move |_, _, _| right_down.set(right_down.get() + 1),
                );
            let _submit = Button::text(
                "submit",
                "Submit",
                ButtonVariant::Primary,
                ButtonSize::Md,
                t,
            )
            .disabled(disabled)
            .busy(busy)
            .on_click(move |_, _, _| normal.set(normal.get() + 1));
            assert_eq!(
                Rc::strong_count(&calls),
                if disabled || busy { 1 } else { 4 }
            );
            assert_eq!(Rc::strong_count(&tip), 2);
        }
    }

    #[test]
    fn busy_and_disabled_secondary_actions_release_their_handlers() {
        let t = ThemeTokens::default();
        for (disabled, busy) in [(true, false), (false, true), (false, false)] {
            let actions = Rc::new(Cell::new(0));
            let click = actions.clone();
            let press = actions.clone();
            let mut row = Button::surface("action", None, None, t)
                .disabled(disabled)
                .busy(busy)
                .on_click_in_row(move |_, _, _| click.set(click.get() + 1));
            let control = row.downcast_mut::<gpui::Stateful<gpui::Div>>().unwrap();
            assert_eq!(
                control.interactivity().element_id == Some("action".into()),
                !disabled && !busy
            );
            let _menu = Button::compact_icon("popup", Icon::More, t)
                .disabled(disabled)
                .busy_with_tip(busy, "Loading")
                .on_left_down(move |_, _, _| press.set(press.get() + 1));
            assert_eq!(
                Rc::strong_count(&actions),
                if disabled || busy { 1 } else { 3 }
            );
        }
    }

    #[test]
    fn selected_disabled_surfaces_keep_geometry_and_their_selection() {
        for size in UiSize::ALL {
            for theme in ["graphite", "paper"] {
                let t = ThemeTokens::resolve_scaled(theme, None, size);
                for (control, regular, height) in [
                    (
                        chip_button("chip", "Fit", true, t),
                        chip_button("chip", "Fit", true, t),
                        t.control_h_sm,
                    ),
                    (
                        Button::icon("fit", Icon::Fit, t),
                        Button::icon("fit", Icon::Fit, t).selected(true),
                        t.control_h_md,
                    ),
                    (
                        Button::compact_icon("fit", Icon::Fit, t),
                        Button::compact_icon("fit", Icon::Fit, t).selected(true),
                        t.control_h_sm,
                    ),
                    (
                        Button::text("fit", "Fit", ButtonVariant::Secondary, ButtonSize::Md, t),
                        Button::text("fit", "Fit", ButtonVariant::Secondary, ButtonSize::Md, t)
                            .selected(true),
                        t.control_h_md,
                    ),
                ] {
                    let (mut regular, bound) = regular.resolve(());
                    assert!(bound.is_some());
                    let (mut blocked, action) = control.selected(true).disabled(true).resolve(());
                    assert!(action.is_none());
                    assert_eq!(
                        blocked.interactivity().element_id,
                        regular.interactivity().element_id
                    );
                    assert_eq!(blocked.style().background, Some(t.selected.into()));
                    assert_eq!(blocked.style().size.height, Some(height.into()));
                    assert_eq!(blocked.style().size, regular.style().size);
                    assert_eq!(blocked.style().min_size, regular.style().min_size);
                }
            }
        }
    }
}
