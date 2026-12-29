//! GPUI translates a focused button's keyboard activation into a click.
//! Bind a single command to pointer/keyboard and native accessibility actions.
use gpui::{
    AccessibleAction, Context, Div, FocusHandle, Role, SharedString, Stateful, Window, div,
    prelude::*,
};

pub(super) fn command_button<T: 'static>(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    focus: &FocusHandle,
    cx: &Context<T>,
    invoke: impl Fn(&mut T, &mut Window, &mut Context<T>) + Clone + 'static,
) -> Stateful<Div> {
    let weak = cx.weak_entity();
    let click = invoke.clone();
    div()
        // The public name may recur after unmount. GPUI derives the system
        // node from this element path, so use the live control's focus ID.
        .id(focus)
        .track_focus(focus)
        .role(Role::Button)
        .accessibility_id(id)
        .aria_label(label)
        .on_click(cx.listener(move |view, _, window, cx| click(view, window, cx)))
        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
            let _ = weak.update(cx, |view, cx| invoke(view, window, cx));
        })
}
