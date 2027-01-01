//! Shared Iris controls, visual theme tokens, and embedded monochrome icons.
//!
//! The window owns values, focus and authorization. The developer gallery
//! mounts this exact module directly as a standalone example submodule, so
//! `kit` stays strictly self-contained with zero imports from sibling `ui/*`
//! modules.
#![allow(dead_code)]

pub(crate) mod button;
#[path = "../controls/command_button.rs"]
mod command_button;
pub(crate) mod form;
pub(crate) mod icons;
pub(crate) mod list;
pub(crate) mod modal;
mod model;
pub(crate) mod surface;
pub(crate) mod tokens;

#[allow(unused_imports)]
pub(crate) use button::{
    Button, ButtonSize, ButtonStyle, ButtonVariant, GHOST_GROUP, icon_on_ghost, pill_row,
    style_back_button, style_button, style_chip_button, style_icon_button, style_mono_button,
    style_pill_button, style_round_button, style_title_button,
};
pub(crate) use command_button::command_button;
#[allow(unused_imports)]
pub(crate) use form::{
    StepAvailability, check_indicator, checkbox, input_box, input_frame, segmented, segmented_bar,
    segmented_pick, setting_card, setting_row, stepper, stepper_frame, stepper_value,
    stepper_with_reset, style_segment, toggle, toggle_indicator, with_check_indicator,
};
#[allow(unused_imports)]
pub(crate) use icons::{Glyph, IconSize, file_glyph};
#[allow(unused_imports)]
pub(crate) use list::{
    LIST_ROW_GROUP, ListRowStyle, RowDensity, breadcrumb_bar, breadcrumb_chip, breadcrumb_sep,
    kb_focus_ring_overlay, list_row_body, middle_ellipsis_title, row_action_icon,
    scrollbar_geometry, split_filename_tail, style_list_row, style_select_row, with_hover_actions,
    with_kb_focus_ring,
};
#[allow(unused_imports)]
pub(crate) use modal::{
    MenuLine, MenuScroll, menu_arrow, menu_backdrop, menu_choice, menu_divider, menu_fold,
    menu_group, menu_label, menu_line, menu_panel, menu_reset, menu_step, menu_stepper,
    menu_switch, menu_value, modal_backdrop, modal_body, modal_card, modal_footer, modal_header,
};
#[allow(unused_imports)]
pub(crate) use model::{
    Appearance, BuiltinThemeInfo, Colors, ControlState, Metrics, PanelBounds, UiSize,
    builtin_theme_id, builtin_themes, compact, panel_bounds,
};
#[allow(unused_imports)]
pub(crate) use surface::{
    BadgeTone, BannerTone, badge, badge_pill, color_dot, divider_h, dock_sep, empty_state_card,
    facts, floating_dock, floating_surface, keycap, panel_header, section_label, stats_hud_surface,
    status_banner, style_tab_item, tab_strip, theme_swatch, toast_pill, tooltip_view,
};
#[allow(unused_imports)]
pub(crate) use tokens::{
    FLOAT_GAP, FONT_MONO, FONT_UI, ROW_H, SPACE_LG, SPACE_MD, SPACE_SM, SPACE_XS,
    TIMELINE_ACTIVE_H, TIMELINE_HIT_H, TIMELINE_IDLE_H, ThemeTokens,
};

use gpui::{
    App, Context, Div, ElementId, FocusHandle, Global, Role, SharedString, Stateful, Window, div,
    prelude::*, px, relative, rgba, svg,
};
use std::borrow::Cow;

/// Text that leads what follows it.
pub(crate) fn strong<E: gpui::Styled>(el: E, a: Appearance) -> E {
    el.font_family(a.strong_font_name().to_owned())
        .font_weight(gpui::FontWeight::SEMIBOLD)
}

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

/// Process-local hash for dynamic UI keys so element IDs never embed raw paths or URLs.
pub(crate) fn stable_ui_hash(key: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, RandomState};
    use std::sync::LazyLock;

    static HASHER: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    HASHER.hash_one(key)
}

/// Builds a stable GPUI [`ElementId`] from a static prefix and any hashable key.
pub(crate) fn stable_element_id(prefix: &'static str, key: impl std::hash::Hash) -> ElementId {
    (prefix, stable_ui_hash(key)).into()
}

#[inline]
fn is_line_break_char(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\x0B' | '\x0C' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

/// Flattens embedded line breaks into single spaces so external metadata labels
/// never split onto unexpected lines.
pub(crate) fn normalize_single_line(text: SharedString) -> SharedString {
    let has_candidate = text
        .as_bytes()
        .iter()
        .any(|&b| matches!(b, b'\n' | b'\r' | 0x0B | 0x0C | 0xC2 | 0xE2));
    if !has_candidate || !text.contains(is_line_break_char) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            c if is_line_break_char(c) => out.push(' '),
            other => out.push(other),
        }
    }
    SharedString::from(out)
}

/// Shrink-safe single-line truncated text container using GPUI's native `.truncate()`.
pub(crate) fn ellipsis_text(text: impl Into<SharedString>) -> Div {
    ellipsis_text_lines(text, 1)
}

/// Shrink-safe single- or multi-line truncated text container.
///
/// Single-line (`max_lines <= 1`) uses `.truncate()`; multi-line (`max_lines >= 2`)
/// keeps normal wrapping with `.text_ellipsis().line_clamp(max_lines)` without
/// chaining `.truncate()` (which would disable wrapping).
pub(crate) fn ellipsis_text_lines(text: impl Into<SharedString>, max_lines: usize) -> Div {
    let text = normalize_single_line(text.into());
    if max_lines <= 1 {
        div().min_w(px(0.)).overflow_hidden().truncate().child(text)
    } else {
        div()
            .min_w(px(0.))
            .overflow_hidden()
            .text_ellipsis()
            .line_clamp(max_lines)
            .child(text)
    }
}

/// Horizontal centered flex row with `gap` in logical pixels.
#[inline]
pub(crate) fn hstack(gap: f32) -> Div {
    div().flex().items_center().gap(px(gap))
}

/// Vertical flex column with `gap` in logical pixels.
#[inline]
pub(crate) fn vstack(gap: f32) -> Div {
    div().flex().flex_col().gap(px(gap))
}

/// Space-between horizontal centered flex row with `gap` in logical pixels.
#[inline]
pub(crate) fn hbetween(gap: f32) -> Div {
    div().flex().items_center().justify_between().gap(px(gap))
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
    let t = a.tokens();
    let button = button
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .h(t.icon_hit)
        .min_w(t.icon_hit)
        .rounded(t.r_sm)
        .border_1()
        .border_color(rgba(0))
        .cursor_pointer()
        .text_color(t.text)
        .hover(move |s| s.bg(t.hover))
        .active(move |s| s.bg(t.selected))
        .focus_visible(move |s| s.border_color(t.accent).bg(t.hover))
        .child(svg().data(image).size(t.icon_md).text_color(t.text));
    match kind {
        Icon::Plain => button,
        Icon::Named(label) => button.gap(t.sp_1).px(px(6.)).child(label),
        Icon::Open(label) => button
            .px(px(14.))
            .gap(t.sp_2)
            .h(t.dock_h)
            .border_color(t.line)
            .bg(t.surface)
            .child(label),
    }
}

/// Its parent owns hit testing, focus, accessible value and actions.
pub(crate) fn track(a: Appearance, group: &'static str, progress: f32, timeline: bool) -> Div {
    let t = a.tokens();
    let color = if timeline {
        t.timeline_fill
    } else {
        t.text_muted
    };
    let end_r = t.timeline_end_radius();
    div()
        .relative()
        .w_full()
        .h(t.timeline_idle)
        .rounded(end_r)
        .bg(t.timeline_track)
        .group_hover(group, move |s| s.h(t.timeline_active))
        .child(
            div()
                .h_full()
                .w(relative(model::fraction(progress)))
                .rounded(end_r)
                .bg(color),
        )
}

/// The track of a value with zero in the middle, such as contrast. It fills
/// from there, so an untouched value shows nothing but its mark.
pub(crate) fn balance_track(a: Appearance, group: &'static str, progress: f32) -> Div {
    let t = a.tokens();
    let progress = model::fraction(progress);
    let offset = progress - 0.5;
    let ink = if offset == 0. { t.text_dim } else { t.accent };
    let mark = px(10.);
    div()
        .relative()
        .w_full()
        .h(t.timeline_idle)
        .rounded(t.timeline_end_radius())
        .bg(t.timeline_track)
        .group_hover(group, move |s| s.h(t.timeline_active))
        .child(
            div()
                .absolute()
                .h_full()
                .left(relative(progress.min(0.5)))
                .w(relative(offset.abs()))
                .bg(ink),
        )
        .child(
            div()
                .absolute()
                .left(relative(progress))
                .ml(px(-1.))
                .top(relative(0.5))
                .mt(-mark / 2.)
                .w(px(2.))
                .h(mark)
                .bg(ink),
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
    let t = a.tokens();
    let m = a.metrics();
    let button = if state.enabled() {
        command_button(id, name.clone(), focus, cx, invoke)
            .cursor_pointer()
            .hover(move |v| v.bg(t.hover))
            .active(move |v| v.bg(t.selected))
            .focus_visible(move |v| v.border_color(t.accent))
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
            v.aria_toggled(on.into()).when(on, |v| v.bg(t.selected))
        })
        .when(show_hint, |v| v.aria_description(hint.clone()))
        .flex()
        .flex_none()
        .min_w_0()
        .h(t.row_h)
        .min_h(t.row_h)
        .rounded(t.r_sm)
        // Leave the 4px padding and 1px border on each side inside the
        // row. GPUI's inherited line height would grow the 28px layout.
        .text_size(t.text_md)
        .line_height(px(m.row - 10.))
        .items_center()
        .justify_between()
        .gap(t.sp_2)
        .px(px(10.))
        .py(px(4.))
        .border_1()
        .border_color(rgba(0))
        .text_color(if state.enabled() { t.text } else { t.text_dim })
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
                    .text_size(t.text_sm)
                    .line_height(px(m.row - 10.))
                    .text_color(if state.enabled() {
                        t.text_muted
                    } else {
                        t.text_faint
                    })
                    .child(hint),
            )
        })
}

#[cfg(test)]
mod tests;
