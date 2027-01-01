//! Theme-driven Direction C action buttons and composable `Stateful<Div>` style decorators.
#![allow(dead_code)]

use gpui::{
    AccessibleAction, AnyElement, AnyView, App, ClickEvent, Context, Div, ElementId, FocusHandle,
    FontWeight, MouseButton, Rgba, Role, SharedString, Stateful, StyleRefinement, Svg, Window, div,
    prelude::*, px, rgba,
};

use super::icons::{self, Glyph, IconSize};
use super::tokens::ThemeTokens;

pub const GHOST_GROUP: &str = "kit-ghost";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Ghost,
    Danger,
    Chip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    Xs,
    Sm,
    Md,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonStyle {
    pub variant: ButtonVariant,
    pub size: ButtonSize,
    pub selected: bool,
    pub disabled: bool,
    pub busy: bool,
}

impl ButtonStyle {
    pub const fn new(variant: ButtonVariant, size: ButtonSize) -> Self {
        Self {
            variant,
            size,
            selected: false,
            disabled: false,
            busy: false,
        }
    }

    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
    pub const fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub const fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }
    #[inline]
    pub const fn enabled(self) -> bool {
        !self.disabled && !self.busy
    }
}

fn gate_enabled(el: Stateful<Div>, enabled: bool) -> Stateful<Div> {
    if enabled {
        el
    } else {
        el.opacity(0.45).cursor_default()
    }
}

fn style_ghost_states(
    el: Stateful<Div>,
    enabled: bool,
    selected: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    gate_enabled(
        el.when(selected, |d| d.bg(t.selected)).when(enabled, |d| {
            d.group(GHOST_GROUP)
                .cursor_pointer()
                .when(!selected, |d| {
                    d.hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
        }),
        enabled,
    )
}

pub fn resolve_action<A>(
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

/// Even a disabled inline control must isolate clicks from its enclosing list row.
pub fn bind_in_row(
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

pub fn icon_on_ghost(glyph: Glyph, size: IconSize, color: Rgba, t: ThemeTokens) -> Svg {
    icons::render(glyph, size, color, t).group_hover(GHOST_GROUP, move |s| s.text_color(t.text))
}

/// Decorates an existing `Stateful<Div>` with Direction C button geometry, fills, and focus ring
/// without altering its AccessKit ID, role, focus handle, or listeners.
pub fn style_button(el: Stateful<Div>, style: ButtonStyle, t: ThemeTokens) -> Stateful<Div> {
    let (enabled, selected) = (style.enabled(), style.selected);
    let xs_h = px((f32::from(t.control_h_sm) - 2.).max(20.));
    let (h, pad_x, text_sz, default_r) = match style.size {
        ButtonSize::Xs => (xs_h, px(7.), t.text_xs, t.r_sm),
        ButtonSize::Sm => (t.control_h_sm, t.sp_2, t.text_sm, t.r_sm),
        ButtonSize::Md => (t.control_h_md, t.sp_3, t.text_md, t.r_md),
    };
    let is_ghost = style.variant == ButtonVariant::Ghost;
    let is_chip = style.variant == ButtonVariant::Chip;
    let base = el
        .flex_none()
        .h(h)
        .px(if is_ghost { px(6.) } else { pad_x })
        .flex()
        .items_center()
        .justify_center()
        .gap(px(if is_chip { 5. } else { 6. }))
        .rounded(if is_ghost || is_chip {
            t.r_sm
        } else {
            default_r
        })
        .border_1()
        .text_size(text_sz)
        .whitespace_nowrap();

    let cta_states = |d: Stateful<Div>, hover_bg: Rgba, hover_fg: Rgba| {
        gate_enabled(
            d.when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                    .active(|s| s.opacity(0.85))
                    .focus_visible(move |s| s.border_color(t.text))
            }),
            enabled,
        )
    };
    match style.variant {
        ButtonVariant::Primary => cta_states(
            base.bg(t.accent)
                .border_color(t.accent)
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.on_accent),
            t.accent_hover,
            t.on_accent,
        ),
        ButtonVariant::Danger => cta_states(
            base.bg(if selected { t.danger_tint } else { t.hover })
                .border_color(rgba(0))
                .text_color(t.danger),
            t.danger,
            t.bg,
        ),
        ButtonVariant::Secondary | ButtonVariant::Chip => gate_enabled(
            base.bg(if selected { t.selected } else { t.hover })
                .border_color(rgba(0))
                .text_color(if selected { t.text } else { t.text_muted })
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .when(!selected, |d| {
                            d.hover(move |s| s.bg(t.selected).text_color(t.text))
                        })
                        .active(move |s| s.bg(t.selected))
                        .focus_visible(move |s| s.border_color(t.accent))
                }),
            enabled,
        ),
        ButtonVariant::Ghost => style_ghost_states(
            base.border_color(rgba(0))
                .text_color(if selected { t.text } else { t.text_dim }),
            enabled,
            selected,
            t,
        ),
    }
}

pub fn style_icon_button(
    el: Stateful<Div>,
    glyph: Glyph,
    compact: bool,
    selected: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let enabled = !disabled;
    let (h, icon_sz) = if compact {
        (t.control_h_sm, IconSize::Sm)
    } else {
        (t.control_h_md, IconSize::Md)
    };
    let fg = if selected { t.text } else { t.text_dim };
    style_ghost_states(
        el.flex_none()
            .h(h)
            .min_w(h)
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.r_sm)
            .border_1()
            .border_color(rgba(0))
            .text_color(fg),
        enabled,
        selected,
        t,
    )
    .child(
        icons::render(glyph, icon_sz, fg, t).when(enabled && !selected, |s| {
            s.group_hover(GHOST_GROUP, move |st| st.text_color(t.text))
        }),
    )
}

pub fn style_back_button(el: Stateful<Div>, t: ThemeTokens) -> Stateful<Div> {
    style_button(
        el,
        ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Md),
        t,
    )
    .w(t.control_h_md)
    .px_0()
    .justify_center()
    .text_size(px((f32::from(t.text_lg) * 1.35).round()))
    .child("‹")
}

pub fn style_title_button(
    el: Stateful<Div>,
    glyph: Glyph,
    open: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let ink = if open { t.text } else { t.text_dim };
    el.flex_none()
        .size(t.control_h_sm)
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .group(GHOST_GROUP)
        .cursor_pointer()
        .hover(move |s| s.bg(t.hover))
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent))
        .child(icon_on_ghost(glyph, IconSize::Md, ink, t))
}

pub fn style_mono_button(
    el: Stateful<Div>,
    selected: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    style_button(
        el,
        ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .selected(selected)
            .disabled(disabled),
        t,
    )
    .font_family(t.font_mono)
}

pub fn style_chip_button(
    el: Stateful<Div>,
    active: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    style_button(
        el,
        ButtonStyle::new(ButtonVariant::Chip, ButtonSize::Sm)
            .selected(active)
            .disabled(disabled),
        t,
    )
}

enum Face {
    Framed(ButtonVariant, ButtonSize),
    Icon {
        glyph: Glyph,
        compact: bool,
    },
    Surface {
        hover: Option<Box<StyleRefinement>>,
        active: Option<Box<StyleRefinement>>,
    },
}

type TooltipBuilder = Box<dyn Fn(&mut Window, &mut App) -> AnyView + 'static>;

/// Self-contained Direction C button builder sealing availability, AccessKit semantics,
/// focus visibility, and event registration in one pass.
pub struct Button {
    id: ElementId,
    accessibility_id: Option<SharedString>,
    aria_label: SharedString,
    aria_description: Option<SharedString>,
    aria_toggled: Option<bool>,
    focus: Option<FocusHandle>,
    face: Face,
    theme: ThemeTokens,
    label: Option<SharedString>,
    leading: Option<Glyph>,
    mono: bool,
    selected: bool,
    disabled: bool,
    busy: bool,
    style: StyleRefinement,
    extra_children: Vec<AnyElement>,
    stop_buttons: Vec<MouseButton>,
    tooltip: Option<TooltipBuilder>,
}

impl Styled for Button {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for Button {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.extra_children.extend(elements);
    }
}

impl FluentBuilder for Button {}

impl Button {
    fn new(
        id: impl Into<ElementId>,
        aria_label: impl Into<SharedString>,
        face: Face,
        t: ThemeTokens,
    ) -> Self {
        Self {
            id: id.into(),
            accessibility_id: None,
            aria_label: aria_label.into(),
            aria_description: None,
            aria_toggled: None,
            focus: None,
            face,
            theme: t,
            label: None,
            leading: None,
            mono: false,
            selected: false,
            disabled: false,
            busy: false,
            style: StyleRefinement::default(),
            extra_children: Vec::new(),
            stop_buttons: Vec::new(),
            tooltip: None,
        }
    }

    pub fn text(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        variant: ButtonVariant,
        size: ButtonSize,
        t: ThemeTokens,
    ) -> Self {
        let label = label.into();
        let mut btn = Self::new(id, label.clone(), Face::Framed(variant, size), t);
        btn.label = Some(label);
        btn
    }

    pub fn primary(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        Self::text(id, label, ButtonVariant::Primary, ButtonSize::Md, t)
    }
    pub fn secondary(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        Self::text(id, label, ButtonVariant::Secondary, ButtonSize::Md, t)
    }
    pub fn ghost(id: impl Into<ElementId>, label: impl Into<SharedString>, t: ThemeTokens) -> Self {
        Self::text(id, label, ButtonVariant::Ghost, ButtonSize::Sm, t)
    }
    pub fn danger(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        Self::text(id, label, ButtonVariant::Danger, ButtonSize::Md, t)
    }
    pub fn chip(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        active: bool,
        t: ThemeTokens,
    ) -> Self {
        Self::text(id, label, ButtonVariant::Chip, ButtonSize::Sm, t).selected(active)
    }

    pub fn mono(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        aria_label: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        let mut btn = Self::new(
            id,
            aria_label,
            Face::Framed(ButtonVariant::Ghost, ButtonSize::Sm),
            t,
        );
        btn.label = Some(label.into());
        btn.mono = true;
        btn
    }

    pub fn icon(
        id: impl Into<ElementId>,
        glyph: Glyph,
        aria_label: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        Self::new(
            id,
            aria_label,
            Face::Icon {
                glyph,
                compact: false,
            },
            t,
        )
    }

    pub fn compact_icon(
        id: impl Into<ElementId>,
        glyph: Glyph,
        aria_label: impl Into<SharedString>,
        t: ThemeTokens,
    ) -> Self {
        Self::new(
            id,
            aria_label,
            Face::Icon {
                glyph,
                compact: true,
            },
            t,
        )
    }

    pub fn surface(
        id: impl Into<ElementId>,
        aria_label: impl Into<SharedString>,
        hover: Option<StyleRefinement>,
        active: Option<StyleRefinement>,
        t: ThemeTokens,
    ) -> Self {
        let face = Face::Surface {
            hover: hover.map(Box::new),
            active: active.map(Box::new),
        };
        Self::new(id, aria_label, face, t)
    }

    pub fn accessibility_id(mut self, id: impl Into<SharedString>) -> Self {
        self.accessibility_id = Some(id.into());
        self
    }
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = label.into();
        self
    }
    pub fn aria_description(mut self, desc: impl Into<SharedString>) -> Self {
        let desc = desc.into();
        if !desc.is_empty() {
            self.aria_description = Some(desc);
        }
        self
    }
    pub fn toggled(mut self, on: bool) -> Self {
        self.aria_toggled = Some(on);
        self.selected = on;
        self
    }
    pub fn focus_handle(mut self, focus: &FocusHandle) -> Self {
        self.focus = Some(focus.clone());
        self
    }
    pub fn leading_icon(mut self, glyph: Glyph) -> Self {
        self.leading = Some(glyph);
        self
    }
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn busy(mut self, busy: bool) -> Self {
        self.busy = busy;
        self
    }
    pub fn stop_mouse_down(mut self, button: MouseButton) -> Self {
        self.stop_buttons.push(button);
        self
    }
    pub fn tooltip(mut self, build: impl Fn(&mut Window, &mut App) -> AnyView + 'static) -> Self {
        self.tooltip = Some(Box::new(build));
        self
    }

    #[inline]
    pub fn is_enabled(&self) -> bool {
        !self.disabled && !self.busy
    }

    fn resolve<A>(self, actions: A) -> (Stateful<Div>, Option<A>) {
        let t = self.theme;
        let enabled = self.is_enabled();
        let busy = self.busy;
        let mut base = match &self.focus {
            Some(handle) => div().id(handle),
            None => div().id(self.id),
        }
        .role(Role::Button)
        .aria_label(self.aria_label)
        .when_some(self.accessibility_id, |d, id| d.accessibility_id(id))
        .when_some(self.aria_description, |d, desc| d.aria_description(desc))
        .when_some(self.aria_toggled, |d, on| d.aria_toggled(on.into()))
        .when_some(self.tooltip, |d, tip| d.tooltip(tip));
        if enabled {
            base = base.when_some(self.focus.as_ref(), |d, h| d.track_focus(h));
        } else {
            base = base.a11y_synthetic_children(move |tree| {
                tree.parent_node().set_disabled();
                if busy {
                    tree.parent_node().set_busy();
                }
            });
        }
        for mouse_btn in self.stop_buttons {
            base = base.on_mouse_down(mouse_btn, |_, _, cx| cx.stop_propagation());
        }

        let mut base = match self.face {
            Face::Framed(variant, size) => {
                let icon_sz = if matches!(size, ButtonSize::Md) {
                    IconSize::Md
                } else {
                    IconSize::Sm
                };
                let fg = match variant {
                    ButtonVariant::Primary => t.on_accent,
                    ButtonVariant::Danger => t.danger,
                    _ if self.selected => t.text,
                    ButtonVariant::Ghost => t.text_dim,
                    ButtonVariant::Secondary | ButtonVariant::Chip => t.text_muted,
                };
                style_button(
                    base,
                    ButtonStyle {
                        variant,
                        size,
                        selected: self.selected,
                        disabled: self.disabled,
                        busy: self.busy,
                    },
                    t,
                )
                .when(self.mono, |d| d.font_family(t.font_mono))
                .when_some(self.leading, |d, g| {
                    let svg = icons::render(g, icon_sz, fg, t);
                    d.child(
                        if variant == ButtonVariant::Ghost && enabled && !self.selected {
                            svg.group_hover(GHOST_GROUP, move |s| s.text_color(t.text))
                        } else {
                            svg
                        },
                    )
                })
                .when_some(self.label, |d, text| d.child(text))
            }
            Face::Icon { glyph, compact } => {
                style_icon_button(base, glyph, compact, self.selected, !enabled, t)
            }
            Face::Surface { hover, active } => gate_enabled(
                base.when(self.selected, |d| d.bg(t.selected))
                    .when(enabled, |d| {
                        d.cursor_pointer()
                            .group(GHOST_GROUP)
                            .when_some(hover, |d, st| d.hover(|_| *st))
                            .when_some(active, |d, st| d.active(|_| *st))
                            .focus_visible(move |s| s.border_color(t.accent))
                    }),
                enabled,
            ),
        };

        base.style().refine(&self.style);
        if !self.extra_children.is_empty() {
            base = base.children(self.extra_children);
        }
        (base, enabled.then_some(actions))
    }

    pub fn on_press(
        self,
        invoke: impl Fn(&mut Window, &mut App) + Clone + 'static,
    ) -> Stateful<Div> {
        let (base, invoke) = self.resolve(invoke);
        base.when_some(invoke, |d, invoke| {
            let click = invoke.clone();
            d.on_click(move |_, window, cx| click(window, cx))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    invoke(window, cx)
                })
        })
    }

    pub fn on_press_in_row(
        self,
        invoke: impl Fn(&mut Window, &mut App) + Clone + 'static,
    ) -> AnyElement {
        let (base, invoke) = self.resolve(invoke);
        let ax_invoke = invoke.clone();
        let click = invoke.map(|f| move |_: &ClickEvent, w: &mut Window, cx: &mut App| f(w, cx));
        bind_in_row(base, click)
            .when_some(ax_invoke, |d, f| {
                d.on_a11y_action(AccessibleAction::Click, move |_, w, cx| f(w, cx))
            })
            .into_any_element()
    }

    pub fn on_click(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, click) = self.resolve(click);
        base.when_some(click, |d, click| d.on_click(click))
            .into_any_element()
    }

    pub fn on_activate<T: 'static>(
        self,
        cx: &Context<T>,
        invoke: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
    ) -> Stateful<Div> {
        let weak = cx.weak_entity();
        let (base, invoke) = self.resolve(invoke);
        base.when_some(invoke, |d, invoke| {
            let click = invoke.clone();
            d.on_click(cx.listener(move |view, _, window, cx| click(view, window, cx)))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = weak.update(cx, |view, cx| invoke(view, window, cx));
                })
        })
    }

    pub fn on_click_in_row(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, click) = self.resolve(click);
        bind_in_row(base, click).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use gpui::{CursorStyle, InteractiveElement, Styled, div};

    use super::super::icons::Glyph;
    use super::super::tokens::ThemeTokens;
    use super::{Button, ButtonSize, ButtonStyle, ButtonVariant, style_button, style_icon_button};

    #[test]
    fn disabled_and_busy_buttons_drop_callbacks_and_keep_selected_fill() {
        let t = ThemeTokens::default();
        for (disabled, busy) in [(true, false), (false, true), (true, true), (false, false)] {
            let calls = Rc::new(Cell::new(0));
            let (c1, c2) = (calls.clone(), calls.clone());
            let _p = Button::primary("p", "Apply", t)
                .disabled(disabled)
                .busy(busy)
                .on_click(move |_, _, _| c1.set(c1.get() + 1));
            let _c = Button::chip("c", "Active", true, t)
                .disabled(disabled)
                .busy(busy)
                .on_click_in_row(move |_, _, _| c2.set(c2.get() + 1));
            let enabled = !disabled && !busy;
            assert_eq!(Rc::strong_count(&calls), if enabled { 3 } else { 1 });

            let st = ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md)
                .selected(true)
                .disabled(disabled)
                .busy(busy);
            let mut styled = style_button(div().id("s"), st, t);
            assert_eq!(styled.style().background, Some(t.selected.into()));
            let exp = if enabled {
                (Some(CursorStyle::PointingHand), None)
            } else {
                (Some(CursorStyle::Arrow), Some(0.45))
            };
            assert_eq!((styled.style().mouse_cursor, styled.style().opacity), exp);
        }
    }

    #[test]
    fn all_variants_and_icon_decorators_resolve_cleanly_across_themes() {
        use ButtonSize::{Md, Sm, Xs};
        use ButtonVariant::{Chip, Danger, Ghost, Primary, Secondary};
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            for v in [Primary, Secondary, Ghost, Danger, Chip] {
                for sz in [Xs, Sm, Md] {
                    let mut el = style_button(div().id("v"), ButtonStyle::new(v, sz), t);
                    assert_eq!(el.style().mouse_cursor, Some(CursorStyle::PointingHand));
                }
            }
            let mut prim = style_button(div().id("prim"), ButtonStyle::new(Primary, Md), t);
            assert_eq!(prim.style().background, Some(t.accent.into()));
            assert_eq!(prim.style().text.color, Some(t.on_accent.into()));
            let mut icon = style_icon_button(div().id("ico"), Glyph::Play, false, true, false, t);
            assert_eq!(icon.style().background, Some(t.selected.into()));
            assert_eq!(icon.style().text.color, Some(t.text.into()));
        }
    }
}
