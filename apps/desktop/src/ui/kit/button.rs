//! Theme-driven Direction C action buttons and composable `Stateful<Div>` style decorators.
//!
//! Preserves full AccessKit semantics (`Role::Button`, `accessibility_id`, `aria_label`,
//! `aria_description`, optional `aria_toggled`, `set_disabled`/`set_busy`, `focus_visible`)
//! and guarantees one single availability decision (`!disabled && !busy`) governs pointer
//! callbacks, keyboard/AX actions, cursor style, hover/active states, and disabled opacity.
#![allow(dead_code)]

use gpui::{
    AccessibleAction, AnyElement, AnyView, App, ClickEvent, Context, Div, ElementId, FocusHandle,
    FontWeight, MouseButton, MouseDownEvent, Rgba, Role, SharedString, Stateful, StyleRefinement,
    Svg, Window, div, prelude::*, px, rgba,
};

use super::icons::{self, Glyph, IconSize};
use super::model::ControlState;
use super::surface::tooltip_view;
use super::tokens::ThemeTokens;

/// Group name registered on ghost/icon buttons so child glyphs brighten on hover.
pub const GHOST_GROUP: &str = "kit-ghost";

/// Visual appearance variants matching main's Direction C modular button hierarchy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonVariant {
    Primary,
    Secondary,
    Ghost,
    Danger,
    Chip,
    Pill,
}

/// Height and padding scale aligned with [`ThemeTokens`] control metrics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonSize {
    Xs,
    Sm,
    Md,
}

/// Composable visual state for button styling decorators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ButtonStyle {
    pub variant: ButtonVariant,
    pub size: ButtonSize,
    pub selected: bool,
    pub accent_when_selected: bool,
    pub disabled: bool,
    pub busy: bool,
}

impl ButtonStyle {
    pub const fn new(variant: ButtonVariant, size: ButtonSize) -> Self {
        Self {
            variant,
            size,
            selected: false,
            accent_when_selected: false,
            disabled: false,
            busy: false,
        }
    }

    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub const fn accent_when_selected(mut self, accent: bool) -> Self {
        self.accent_when_selected = accent;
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

    pub fn with_control_state(mut self, state: ControlState) -> Self {
        self.selected = state.selected.unwrap_or(false);
        self.disabled = state.disabled.is_some();
        self.busy = state.busy.is_some();
        self
    }

    #[inline]
    pub const fn enabled(self) -> bool {
        !self.disabled && !self.busy
    }
}

/// Applies cursor and disabled dimming while gating `action` on `enabled`.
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

/// Renders a glyph inside a `GHOST_GROUP` button that brightens to `t.text` on hover.
pub fn icon_on_ghost(glyph: Glyph, size: IconSize, color: Rgba, t: ThemeTokens) -> Svg {
    icons::render(glyph, size, color, t).group_hover(GHOST_GROUP, move |s| s.text_color(t.text))
}

/// Decorates an existing `Stateful<Div>` (such as `kit::command_button(...)`) with
/// Direction C button geometry, borders, fills, hover/active states, and focus ring
/// without altering its AccessKit ID, role, focus handle, or listeners.
pub fn style_button(el: Stateful<Div>, style: ButtonStyle, t: ThemeTokens) -> Stateful<Div> {
    let enabled = style.enabled();
    let selected = style.selected;
    let (h, pad_x, text_sz, default_radius) = match style.size {
        ButtonSize::Xs => (
            px((f32::from(t.control_h_sm) - 2.).max(20.)),
            px(7.),
            t.text_xs,
            t.r_sm,
        ),
        ButtonSize::Sm => (t.control_h_sm, t.sp_2, t.text_sm, t.r_sm),
        ButtonSize::Md => (t.control_h_md, t.sp_3, t.text_md, t.r_md),
    };
    let radius = match style.variant {
        ButtonVariant::Pill => t.r_pill,
        ButtonVariant::Ghost | ButtonVariant::Chip => t.r_sm,
        ButtonVariant::Primary | ButtonVariant::Secondary | ButtonVariant::Danger => default_radius,
    };
    let pad_x = match style.variant {
        ButtonVariant::Pill => px(10.),
        ButtonVariant::Ghost => px(6.),
        _ => pad_x,
    };
    let gap = match style.variant {
        ButtonVariant::Chip | ButtonVariant::Pill => px(5.),
        _ => px(6.),
    };

    let base = el
        .flex_none()
        .h(h)
        .px(pad_x)
        .flex()
        .items_center()
        .justify_center()
        .gap(gap)
        .rounded(radius)
        .border_1()
        .text_size(text_sz)
        .whitespace_nowrap();

    let base = match style.variant {
        ButtonVariant::Primary => base
            .bg(t.accent)
            .border_color(t.accent)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.on_accent)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(t.accent_hover))
                    .active(|s| s.opacity(0.85))
                    .focus_visible(move |s| s.border_color(t.text))
            }),
        ButtonVariant::Secondary => base
            .bg(if selected { t.selected } else { t.surface })
            .border_color(if selected && style.accent_when_selected {
                t.accent
            } else {
                t.line_strong
            })
            .text_color(if selected { t.text } else { t.text_muted })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .when(!selected, |d| {
                        d.hover(move |s| s.bg(t.hover).text_color(t.text))
                    })
                    .active(move |s| s.bg(t.selected))
                    .focus_visible(move |s| s.border_color(t.accent))
            }),
        ButtonVariant::Ghost => {
            let fg = if selected && style.accent_when_selected {
                t.accent
            } else if selected {
                t.text
            } else {
                t.text_dim
            };
            base.border_color(rgba(0))
                .when(selected, |d| d.bg(t.selected))
                .text_color(fg)
                .when(enabled, |d| {
                    d.group(GHOST_GROUP)
                        .cursor_pointer()
                        .when(!selected, |d| {
                            d.hover(move |s| s.bg(t.hover).text_color(t.text))
                        })
                        .active(move |s| s.bg(t.selected))
                        .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
                })
        }
        ButtonVariant::Danger => base
            .bg(if selected { t.danger_tint } else { t.bg })
            .border_color(t.danger)
            .font_weight(FontWeight::MEDIUM)
            .text_color(t.danger)
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(t.danger).text_color(t.bg))
                    .active(|s| s.opacity(0.85))
                    .focus_visible(move |s| s.border_color(t.text))
            }),
        ButtonVariant::Chip => base
            .bg(if selected { t.selected } else { t.surface })
            .border_color(if selected { t.accent } else { t.line_strong })
            .text_color(if selected { t.text } else { t.text_muted })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(t.hover).text_color(t.text))
                    .active(move |s| s.bg(t.selected))
                    .focus_visible(move |s| s.border_color(t.accent))
            }),
        ButtonVariant::Pill => base
            .bg(if selected { t.accent_tint } else { t.surface })
            .border_color(if selected { t.accent } else { t.line_strong })
            .text_color(if selected { t.accent } else { t.text_muted })
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(move |s| s.bg(t.hover).text_color(t.text))
                    .active(move |s| s.bg(t.selected))
                    .focus_visible(move |s| s.border_color(t.accent))
            }),
    };

    if enabled {
        base
    } else {
        base.opacity(0.45).cursor_default()
    }
}

/// Decorates an existing `Stateful<Div>` (such as `command_button`) as a crisp Direction C
/// square icon button (`compact = false` -> `control_h_md`/`IconSize::Md`, `compact = true`
/// -> `control_h_sm`/`IconSize::Sm`) and mounts the tinted SVG glyph.
pub fn style_icon_button(
    el: Stateful<Div>,
    glyph: Glyph,
    compact: bool,
    selected: bool,
    accent_when_selected: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    let enabled = !disabled;
    let (h, icon_sz) = if compact {
        (t.control_h_sm, IconSize::Sm)
    } else {
        (t.control_h_md, IconSize::Md)
    };
    let fg = if selected && accent_when_selected {
        t.accent
    } else if selected {
        t.text
    } else {
        t.text_dim
    };
    el.flex_none()
        .h(h)
        .min_w(h)
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .text_color(fg)
        .when(selected, |d| d.bg(t.selected))
        .when(enabled, |d| {
            d.group(GHOST_GROUP)
                .cursor_pointer()
                .when(!selected, |d| {
                    d.hover(move |s| s.bg(t.hover).text_color(t.text))
                })
                .active(move |s| s.bg(t.selected))
                .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
        })
        .when(!enabled, |d| d.opacity(0.45).cursor_default())
        .child(
            icons::render(glyph, icon_sz, fg, t).when(enabled && !selected, |s| {
                s.group_hover(GHOST_GROUP, move |st| st.text_color(t.text))
            }),
        )
}

/// Decorates an existing `Stateful<Div>` as a monospace ghost text button (e.g. `1.00×`, `1:1`).
pub fn style_mono_button(
    el: Stateful<Div>,
    selected: bool,
    accent_when_selected: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    style_button(
        el,
        ButtonStyle::new(ButtonVariant::Ghost, ButtonSize::Sm)
            .selected(selected)
            .accent_when_selected(accent_when_selected)
            .disabled(disabled),
        t,
    )
    .font_family(t.font_mono)
}

/// Decorates an existing `Stateful<Div>` as a compact Direction C chip button.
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

/// Decorates an existing `Stateful<Div>` as a rounded pill button.
pub fn style_pill_button(
    el: Stateful<Div>,
    active: bool,
    disabled: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    style_button(
        el,
        ButtonStyle::new(ButtonVariant::Pill, ButtonSize::Sm)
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

/// Self-contained Direction C button builder that seals availability, AccessKit semantics,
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
    trailing: Option<Glyph>,
    mono: bool,
    selected: bool,
    accent_when_selected: bool,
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
            trailing: None,
            mono: false,
            selected: false,
            accent_when_selected: false,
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

    pub fn pill(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        active: bool,
        t: ThemeTokens,
    ) -> Self {
        Self::text(id, label, ButtonVariant::Pill, ButtonSize::Sm, t).selected(active)
    }

    /// Monospace ghost text button (`1.00×`, `1:1`).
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

    /// Standard icon button (`control_h_md` × `IconSize::Md`). Always requires an accessible name.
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

    /// Compact icon button (`control_h_sm` × `IconSize::Sm`). Always requires an accessible name.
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

    /// Custom-content interactive button surface; callers populate children via `.child(...)`.
    pub fn surface(
        id: impl Into<ElementId>,
        aria_label: impl Into<SharedString>,
        hover: Option<StyleRefinement>,
        active: Option<StyleRefinement>,
        t: ThemeTokens,
    ) -> Self {
        Self::new(
            id,
            aria_label,
            Face::Surface {
                hover: hover.map(Box::new),
                active: active.map(Box::new),
            },
            t,
        )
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

    /// Sets `aria_toggled` ONLY for true toggle buttons (not regular command buttons).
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

    pub fn trailing_icon(mut self, glyph: Glyph) -> Self {
        self.trailing = Some(glyph);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn accent_when_selected(mut self, accent: bool) -> Self {
        self.accent_when_selected = accent;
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

    pub fn control_state(mut self, state: ControlState) -> Self {
        if let Some(sel) = state.selected {
            self.selected = sel;
            self.aria_toggled = Some(sel);
        }
        if let Some(reason) = state.reason() {
            self.aria_description = Some(reason.into());
        }
        self.disabled = state.disabled.is_some();
        self.busy = state.busy.is_some();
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

    pub fn disabled_with_tip(
        self,
        disabled: bool,
        reason: impl Into<SharedString>,
        normal: impl Fn(&mut Window, &mut App) -> AnyView + 'static,
    ) -> Self {
        if disabled {
            let reason = reason.into();
            let t = self.theme;
            self.disabled(true)
                .aria_description(reason.clone())
                .tooltip(tooltip_view(t, reason, None))
        } else {
            self.tooltip(normal)
        }
    }

    pub fn busy_with_tip(self, busy: bool, reason: impl Into<SharedString>) -> Self {
        if busy {
            let reason = reason.into();
            let t = self.theme;
            self.busy(true)
                .aria_description(reason.clone())
                .tooltip(tooltip_view(t, reason, None))
        } else {
            self
        }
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
        };
        if let Some(a11y_id) = self.accessibility_id {
            base = base.accessibility_id(a11y_id);
        }
        base = base.role(Role::Button).aria_label(self.aria_label);
        if let Some(desc) = self.aria_description {
            base = base.aria_description(desc);
        }
        if let Some(toggled) = self.aria_toggled {
            base = base.aria_toggled(toggled.into());
        }
        if enabled {
            if let Some(handle) = &self.focus {
                base = base.track_focus(handle);
            }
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
        if let Some(tip_fn) = self.tooltip {
            base = base.tooltip(tip_fn);
        }

        let icon_color_for = |variant: ButtonVariant| match variant {
            ButtonVariant::Primary => t.on_accent,
            ButtonVariant::Danger => t.danger,
            ButtonVariant::Ghost => {
                if self.selected && self.accent_when_selected {
                    t.accent
                } else if self.selected {
                    t.text
                } else {
                    t.text_dim
                }
            }
            ButtonVariant::Pill => {
                if self.selected {
                    t.accent
                } else {
                    t.text_muted
                }
            }
            ButtonVariant::Secondary | ButtonVariant::Chip => {
                if self.selected {
                    t.text
                } else {
                    t.text_muted
                }
            }
        };

        let mut base = match self.face {
            Face::Framed(variant, size) => {
                let icon_sz = match size {
                    ButtonSize::Xs | ButtonSize::Sm => IconSize::Sm,
                    ButtonSize::Md => IconSize::Md,
                };
                let fg = icon_color_for(variant);
                let styled = style_button(
                    base,
                    ButtonStyle {
                        variant,
                        size,
                        selected: self.selected,
                        accent_when_selected: self.accent_when_selected,
                        disabled: self.disabled,
                        busy: self.busy,
                    },
                    t,
                );
                styled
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
                    .when_some(self.trailing, |d, g| {
                        d.child(icons::render(g, icon_sz, fg, t))
                    })
            }
            Face::Icon { glyph, compact } => style_icon_button(
                base,
                glyph,
                compact,
                self.selected,
                self.accent_when_selected,
                !enabled,
                t,
            ),
            Face::Surface { hover, active } => base
                .when(self.selected, |d| d.bg(t.selected))
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .group(GHOST_GROUP)
                        .when_some(hover, |d, st| d.hover(|_| *st))
                        .when_some(active, |d, st| d.active(|_| *st))
                        .focus_visible(move |s| s.border_color(t.accent))
                })
                .when(!enabled, |d| d.opacity(0.45).cursor_default()),
        };

        base.style().refine(&self.style);
        if !self.extra_children.is_empty() {
            base = base.children(self.extra_children);
        }

        if enabled {
            (base, Some(actions))
        } else {
            (base, None)
        }
    }

    /// Binds pointer/keyboard click AND native `AccessibleAction::Click` without needing `Context<T>`.
    pub fn on_press(
        self,
        invoke: impl Fn(&mut Window, &mut App) + Clone + 'static,
    ) -> Stateful<Div> {
        let (base, invoke) = self.resolve(invoke);
        base.when_some(invoke, |d, invoke| {
            let click = invoke.clone();
            d.on_click(move |_, window, cx| click(window, cx))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    invoke(window, cx);
                })
        })
    }

    /// Inline row action with full AccessKit `AccessibleAction::Click` support.
    /// Stops click propagation even when disabled so enclosing rows never activate.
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

    /// Binds pointer/keyboard click (`ClickEvent`) when enabled. Prefer [`Self::on_activate`]
    /// or [`Self::on_press`] when also exposing native `AccessibleAction::Click`.
    pub fn on_click(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, click) = self.resolve(click);
        base.when_some(click, |d, click| d.on_click(click))
            .into_any_element()
    }

    /// Binds both GPUI `on_click` (pointer + Enter/Space) and AccessKit `AccessibleAction::Click`
    /// onto an entity listener, matching `kit::command_button` semantics.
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

    /// Inline row action: stops click propagation even when disabled.
    pub fn on_click_in_row(
        self,
        click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, click) = self.resolve(click);
        bind_in_row(base, click).into_any_element()
    }

    /// Anchor menus open on mouse-down to position against pointer coordinates.
    pub fn on_left_down(
        self,
        press: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let (base, press) = self.resolve(press);
        base.when_some(press, |d, press| d.on_mouse_down(MouseButton::Left, press))
            .into_any_element()
    }

    /// Builds a non-interactive preview/static element (e.g. visual specimens or disabled chips).
    pub fn build_static(self) -> Stateful<Div> {
        let (base, _) = self.resolve(());
        base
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
            let c1 = calls.clone();
            let c2 = calls.clone();
            let _primary = Button::primary("p", "Apply", t)
                .disabled(disabled)
                .busy(busy)
                .on_click(move |_, _, _| c1.set(c1.get() + 1));
            let _chip = Button::chip("c", "Active", true, t)
                .disabled(disabled)
                .busy(busy)
                .on_click_in_row(move |_, _, _| c2.set(c2.get() + 1));
            let enabled = !disabled && !busy;
            assert_eq!(Rc::strong_count(&calls), if enabled { 3 } else { 1 });

            let mut styled = style_button(
                div().id("s"),
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md)
                    .selected(true)
                    .disabled(disabled)
                    .busy(busy),
                t,
            );
            assert_eq!(styled.style().background, Some(t.selected.into()));
            if enabled {
                assert_eq!(styled.style().mouse_cursor, Some(CursorStyle::PointingHand));
                assert!(styled.style().opacity.is_none());
            } else {
                assert_eq!(styled.style().mouse_cursor, Some(CursorStyle::Arrow));
                assert_eq!(styled.style().opacity, Some(0.45));
            }
        }
    }

    #[test]
    fn all_variants_and_icon_decorators_resolve_cleanly_across_themes() {
        for id in ["graphite", "oled", "studio", "glacier", "daylight", "paper"] {
            let t = ThemeTokens::for_theme(id);
            for variant in [
                ButtonVariant::Primary,
                ButtonVariant::Secondary,
                ButtonVariant::Ghost,
                ButtonVariant::Danger,
                ButtonVariant::Chip,
                ButtonVariant::Pill,
            ] {
                for size in [ButtonSize::Xs, ButtonSize::Sm, ButtonSize::Md] {
                    let mut el = style_button(div().id("v"), ButtonStyle::new(variant, size), t);
                    assert_eq!(el.style().mouse_cursor, Some(CursorStyle::PointingHand));
                }
            }
            let mut primary = style_button(
                div().id("prim"),
                ButtonStyle::new(ButtonVariant::Primary, ButtonSize::Md),
                t,
            );
            assert_eq!(primary.style().background, Some(t.accent.into()));
            assert_eq!(primary.style().text.color, Some(t.on_accent.into()));

            let mut icon =
                style_icon_button(div().id("ico"), Glyph::Play, false, true, true, false, t);
            assert_eq!(icon.style().background, Some(t.selected.into()));
            assert_eq!(icon.style().text.color, Some(t.accent.into()));
        }
    }
}
