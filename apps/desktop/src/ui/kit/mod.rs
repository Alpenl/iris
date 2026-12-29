//! Shared Iris controls. The window owns values, focus and authorization.
//! The developer gallery mounts the same components as the live window.
#[path = "../controls/command_button.rs"]
mod command_button;
mod model;

pub(crate) use command_button::command_button;
pub(crate) use model::{Appearance, Change, Colors, ControlState, compact, panel_bounds};

use gpui::{
    App, Context, Div, FocusHandle, Global, Role, SharedString, Stateful, Window, div, prelude::*,
    px, relative, rgb, rgba, svg,
};
use std::borrow::Cow;

struct Installed(Option<&'static str>);
impl Global for Installed {}

/// Register the bundled faces once per GPUI application. GPUI can fall back
/// to the system face if the platform cannot render a bundled font.
pub(crate) fn install_fonts(cx: &mut App) -> Appearance {
    if let Some(fonts) = cx.try_global::<Installed>() {
        return Appearance::new(fonts.0);
    }
    let text = cx.text_system();
    let _ = text.add_fonts(vec![
        Cow::Borrowed(include_bytes!(
            "../../../../../Resources/Fonts/SpaceGrotesk-VariableFont_wght.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../../../Resources/Fonts/IBMPlexMono-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../../../../../Resources/Fonts/IBMPlexMono-Medium.ttf"
        )),
    ]);
    let names = text.all_font_names();
    let alternate = [
        "Menlo",
        "Consolas",
        "DejaVu Sans Mono",
        "Liberation Mono",
        "Noto Sans Mono",
        "Courier New",
    ]
    .into_iter()
    .find(|name| names.iter().any(|entry| entry.as_str() == *name));
    cx.set_global(Installed(alternate));
    Appearance::new(alternate)
}

pub(crate) enum Icon {
    Plain,
    Named(&'static str),
    Open(&'static str),
}

pub(crate) fn icon(
    a: Appearance,
    button: Stateful<Div>,
    image: &'static [u8],
    kind: Icon,
) -> Stateful<Div> {
    let m = a.metrics();
    let p: Colors = a.colors();
    let button = button
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(px(m.icon_hit()))
        .min_w(px(m.icon_hit()))
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .text_color(rgb(p.text))
        .hover(|s| s.bg(rgb(p.hover)))
        .active(|s| s.bg(rgb(p.selected)))
        .focus_visible(|s| s.border_color(rgb(p.accent)).bg(rgb(p.hover)))
        .child(svg().data(image).size(px(m.icon)).text_color(rgb(p.text)));
    match kind {
        Icon::Plain => button,
        Icon::Named(label) => button.gap(px(4.)).px(px(6.)).child(label),
        Icon::Open(label) => button
            .px(px(14.))
            .gap(px(8.))
            .h(px(m.dock))
            .border_color(rgb(p.line))
            .bg(rgb(p.panel))
            .child(label),
    }
}

/// Its parent owns hit testing, focus, accessible value and actions.
pub(crate) fn track(a: Appearance, group: &'static str, progress: f32, timeline: bool) -> Div {
    let p = a.colors();
    let color = if timeline { p.accent } else { p.muted };
    div()
        .relative()
        .w_full()
        .h(px(4.))
        .bg(rgb(p.track))
        .group_hover(group, |s| s.h(px(6.)))
        .child(
            div()
                .h_full()
                .w(relative(model::fraction(progress)))
                .bg(rgb(color)),
        )
}

pub(crate) struct Row {
    pub id: SharedString,
    pub name: SharedString,
    pub hint: SharedString,
    pub state: ControlState,
}

/// Unavailable rows bind no action or focus target. Window callbacks must
/// also recheck the live target and current permission on delivery.
pub(crate) fn row<T: 'static>(
    a: Appearance,
    row: Row,
    focus: &FocusHandle,
    cx: &Context<T>,
    invoke: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
) -> Stateful<Div> {
    let Row {
        id,
        name,
        mut hint,
        state,
    } = row;
    let p = a.colors();
    let m = a.metrics();
    let button = if state.enabled() {
        command_button(id, name.clone(), focus, cx, invoke)
            .cursor_pointer()
            .hover(|v| v.bg(rgb(p.hover)))
            .active(|v| v.bg(rgb(p.selected)))
            .focus_visible(|v| v.border_color(rgb(p.accent)))
    } else {
        let busy = state.busy.is_some();
        hint = state.reason().unwrap_or_default().into();
        div()
            .id(focus)
            .accessibility_id(id)
            .role(Role::Button)
            .aria_label(name.clone())
            .a11y_synthetic_children(move |tree| {
                tree.parent_node().set_disabled();
                if busy {
                    tree.parent_node().set_busy();
                }
            })
    };
    let show_hint = !hint.is_empty();
    // Only real switches publish a toggle value. A highlighted command
    // remains an invocable button on Windows, independent of its focus.
    button
        .when_some(state.selected, |v, on| {
            v.aria_toggled(on.into())
                .when(on, |v| v.bg(rgb(p.selected)))
        })
        .when(show_hint && hint != "›", |v| {
            v.aria_description(hint.clone())
        })
        .flex()
        .flex_none()
        .min_w_0()
        .h(px(m.row))
        .min_h(px(m.row))
        // Leave the 4px padding and 1px border on each side inside the
        // row. GPUI's inherited line height would grow the 28px layout.
        .text_size(px(m.text))
        .line_height(px(m.row - 10.))
        .items_center()
        .justify_between()
        .gap(px(8.))
        .px(px(10.))
        .py(px(4.))
        .border_1()
        .border_color(rgba(0))
        .text_color(rgb(if state.enabled() { p.text } else { p.dim }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .line_height(px(m.row - 10.))
                .child(name),
        )
        .when(show_hint, |v| {
            v.child(
                div()
                    .max_w(px(216.))
                    .truncate()
                    .text_size(px(m.small))
                    .line_height(px(m.row - 10.))
                    .text_color(rgb(if state.enabled() { p.muted } else { p.faint }))
                    .child(hint),
            )
        })
}
