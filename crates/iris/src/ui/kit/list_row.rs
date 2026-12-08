//! Unified virtual-list media/folder rows (`t.row_h`), keyboard focus rings,
//! and interactive draggable virtual scrollbar (callback-only, zero host coupling).

use gpui::{
    AnyElement, App, Div, ElementId, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledImage,
    UniformListScrollHandle, Window, div, point, prelude::FluentBuilder, px, relative,
};
use iris_core::library::Kind;

use super::{badge_pill, icon};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

const ROW_GROUP: &str = "media-list-row";
const SCROLLBAR_GROUP: &str = "iris-vscroll";

/// Non-shifting 1px accent outline overlaid on keyboard-focused list/menu rows.
fn kb_focus_ring_overlay(t: ThemeTokens) -> Div {
    div()
        .absolute()
        .inset_0()
        .rounded(t.radius_sm)
        .border_1()
        .border_color(t.accent)
}

/// Applies the unified keyboard focus ring to an interactive row (e.g. `kit::modal::menu_row`)
/// without adding a duplicate `.hover(...)` handler.
pub(in crate::ui) fn with_kb_focus_ring(
    row: Stateful<Div>,
    kb_focused: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    row.when(kb_focused, |d| {
        d.relative().bg(t.hover).child(kb_focus_ring_overlay(t))
    })
}

pub(in crate::ui) fn kind_glyph(kind: Kind) -> Icon {
    match kind {
        Kind::Video => Icon::Video,
        Kind::Photo => Icon::Photo,
        Kind::Audio => Icon::Music,
    }
}

/// Splits a long media filename into `(truncatable_prefix, fixed_tail)` so narrow sidebars
/// middle-truncate `prefix` with `…` while preserving the trailing distinguishing suffix and
/// file extension (e.g. `_v2.mp4`, `-01.mkv`, `bit.wav`) at any container width or font scale.
pub(in crate::ui) fn split_filename_tail(title: &str) -> (&str, Option<&str>) {
    let Some(dot_idx) = title.rfind('.').filter(|&idx| idx > 0) else {
        return (title, None);
    };
    let ext = &title[dot_idx + 1..];
    if ext.is_empty() || ext.len() > 5 || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return (title, None);
    }
    let stem = &title[..dot_idx];
    let stem_chars = stem.chars().count();
    if stem_chars <= 10 {
        return (title, None);
    }
    let Some((split_at, _)) = stem.char_indices().rev().nth(2) else {
        return (title, None);
    };
    if split_at == 0 {
        return (title, None);
    }
    (&title[..split_at], Some(&title[split_at..]))
}

/// Renders a single-line title that preserves trailing suffix + `.ext` when truncated.
pub(in crate::ui) fn middle_ellipsis_title(title: SharedString, text_size: gpui::Pixels) -> Div {
    let raw = title.as_ref();
    if let (prefix, Some(tail)) = split_filename_tail(raw) {
        let prefix_str = SharedString::from(prefix.to_owned());
        let tail_str = SharedString::from(tail.to_owned());
        div()
            .flex_1()
            .min_w(px(0.))
            .overflow_hidden()
            .flex()
            .items_center()
            .text_size(text_size)
            .child(
                div()
                    .flex_shrink()
                    .min_w(px(0.))
                    .line_clamp(1)
                    .text_ellipsis()
                    .child(prefix_str),
            )
            .child(div().flex_none().whitespace_nowrap().child(tail_str))
    } else {
        div()
            .flex_1()
            .min_w(px(0.))
            .line_clamp(1)
            .text_ellipsis()
            .text_size(text_size)
            .child(title)
    }
}

/// Single-line selectable list row with unified right-side `t.accent` checkmark.
#[allow(clippy::too_many_arguments)]
pub(in crate::ui) fn select_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    trailing_meta: Option<SharedString>,
    active: bool,
    kb_focused: bool,
    mono: bool,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .id(id)
        .relative()
        .h(t.row_h)
        .w_full()
        .flex_none()
        .px(px(10.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(t.text_md)
        .when(mono, |d| d.font_family(mono_font.clone()))
        .when(kb_focused, |d| {
            d.bg(if active { t.selected } else { t.hover })
                .text_color(t.text)
                .child(kb_focus_ring_overlay(t))
        })
        .when(active && !kb_focused, |d| {
            d.bg(t.selected).text_color(t.text)
        })
        .when(!active && !kb_focused, |d| {
            d.text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .line_clamp(1)
                .text_ellipsis()
                .child(label.into()),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .when_some(trailing_meta.filter(|s| !s.is_empty()), |d, meta| {
                    d.child(
                        div()
                            .whitespace_nowrap()
                            .font_family(mono_font)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint)
                            .child(meta),
                    )
                })
                .when(active, |d| d.child(icon(Icon::Check, 12., t.accent))),
        )
}

/// Renders a parent (`..`) or child folder row at `t.row_h`.
pub(in crate::ui) fn folder_row(
    id: impl Into<ElementId>,
    is_up: bool,
    title: impl Into<SharedString>,
    subtitle: Option<SharedString>,
    kb_focused: bool,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let glyph = if is_up { Icon::ArrowUp } else { Icon::Folder };
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .id(id)
        .relative()
        .h(t.row_h)
        .w_full()
        .pl(px(10.))
        .pr(px(14.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(kb_focused, |d| {
            d.bg(t.hover)
                .text_color(t.text)
                .child(kb_focus_ring_overlay(t))
        })
        .when(!kb_focused, |d| {
            d.text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .active(|s| s.bg(t.selected))
        .child(icon(glyph, 14., if is_up { t.text_dim } else { t.accent }))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .line_clamp(1)
                .text_ellipsis()
                .text_size(t.text_md)
                .child(title.into()),
        )
        .when_some(subtitle.filter(|s| !s.is_empty()), |d, sub| {
            d.child(
                div()
                    .flex_shrink()
                    .max_w(px(110.))
                    .min_w(px(0.))
                    .line_clamp(1)
                    .text_ellipsis()
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(sub),
            )
        })
}

pub(in crate::ui) struct MediaRowSpec {
    pub(in crate::ui) kind: Kind,
    pub(in crate::ui) title: SharedString,
    pub(in crate::ui) meta: Option<SharedString>,
    pub(in crate::ui) is_current: bool,
    pub(in crate::ui) kb_focused: bool,
    pub(in crate::ui) is_live: bool,
    pub(in crate::ui) progress: Option<f32>,
    pub(in crate::ui) trailing: Option<AnyElement>,
    pub(in crate::ui) thumbnail: Option<std::sync::Arc<gpui::RenderImage>>,
}

/// Renders a unified catalog or play-queue media row with optional 2px resume bar.
pub(in crate::ui) fn media_row(
    id: impl Into<ElementId>,
    spec: MediaRowSpec,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let mono_font = ThemeFonts::of(cx).mono;
    let glyph = if spec.is_current && spec.kind != Kind::Photo {
        Icon::Play
    } else {
        kind_glyph(spec.kind)
    };
    let glyph_color = if spec.is_current {
        t.accent
    } else {
        t.text_dim
    };
    let ratio = spec
        .progress
        .filter(|r| r.is_finite() && *r > 0.01)
        .map(|r| r.clamp(0.01, 1.0));

    div()
        .id(id)
        .group(ROW_GROUP)
        .relative()
        .h(t.row_h)
        .w_full()
        .pl(px(10.))
        .pr(px(14.))
        .flex()
        .items_center()
        .gap(px(8.))
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(spec.kb_focused, |d| {
            d.bg(if spec.is_current { t.selected } else { t.hover })
                .text_color(t.text)
                .child(kb_focus_ring_overlay(t))
        })
        .when(spec.is_current && !spec.kb_focused, |d| {
            d.bg(t.selected).text_color(t.text)
        })
        .when(!spec.is_current && !spec.kb_focused, |d| {
            d.text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .active(|s| s.bg(t.selected))
        .when(spec.is_current, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top(px(4.))
                    .bottom(px(4.))
                    .w(px(2.))
                    .bg(t.accent),
            )
        })
        .child(match spec.thumbnail {
            Some(image) => gpui::img(image)
                .flex_none()
                .w(px(24.))
                .h(px(24.))
                .object_fit(gpui::ObjectFit::Contain)
                .into_any_element(),
            None => icon(glyph, 14., glyph_color).into_any_element(),
        })
        .child(middle_ellipsis_title(spec.title, t.text_md))
        .when(spec.is_live, |d| d.child(badge_pill("LIVE", true, t, cx)))
        .when_some(
            spec.meta.filter(|m| !m.is_empty() && !spec.is_live),
            |d, meta| {
                d.child(
                    div()
                        .flex_shrink()
                        .max_w(px(110.))
                        .min_w(px(0.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint)
                        .child(meta),
                )
            },
        )
        .when_some(spec.trailing, |d, el| d.child(el))
        .when_some(ratio, |d, r| {
            d.child(
                div()
                    .absolute()
                    .left(px(10.))
                    .right(px(14.))
                    .bottom(px(1.))
                    .h(px(2.))
                    .bg(t.line)
                    .child(div().h_full().w(relative(r)).bg(if spec.is_current {
                        t.accent
                    } else {
                        t.text_faint
                    })),
            )
        })
}

/// Trailing favorite star or remove button inside [`media_row`].
pub(in crate::ui) fn row_action_icon(
    id: impl Into<ElementId>,
    glyph: Icon,
    active_accent: bool,
    always_visible: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(20.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(!always_visible && !active_accent, |d| {
            d.opacity(0.).group_hover(ROW_GROUP, |s| s.opacity(1.))
        })
        .hover(|s| s.bg(t.panel))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(icon(
            glyph,
            12.,
            if active_accent { t.accent } else { t.text_dim },
        ))
}

/// Hit-test outcome when pressing inside a vertical virtual scrollbar track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::ui) enum ThumbHit {
    /// Pointer landed on the thumb; preserve the relative grab offset without jumping.
    OnThumb { grab_offset: f32 },
    /// Pointer landed on the track outside the thumb; jump so the thumb centers on the pointer.
    TrackJump { grab_offset: f32, new_offset: f32 },
}

/// Interactive right-aligned virtual scrollbar: 10px hit zone, 3px->6px thumb expansion on
/// hover/drag, track-click jump, optional right inset (to avoid overlapping a left-docked
/// sidebar's outer resize handle), and drag-start callback (zero host coupling).
pub(in crate::ui) fn interactive_scrollbar(
    id: impl Into<ElementId>,
    handle: &UniformListScrollHandle,
    dragging: bool,
    right_inset: f32,
    t: ThemeTokens,
    on_drag_start: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> Option<Stateful<Div>> {
    let (top, thumb_h) = {
        let state = handle.0.borrow();
        let max_y = f32::from(state.base_handle.max_offset().height);
        let offset = f32::from(state.base_handle.offset().y);
        let view_h = f32::from(state.base_handle.bounds().size.height);
        scrollbar_geometry(view_h, max_y, offset)?
    };
    let handle_down = handle.clone();
    let track = div()
        .id(id)
        .group(SCROLLBAR_GROUP)
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(right_inset.max(0.)))
        .w(px(10.))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, window, cx| {
            let (track_top_y, view_h, max_y, offset_y, cur_x) = {
                let st = handle_down.0.borrow();
                let b = st.base_handle.bounds();
                let off = st.base_handle.offset();
                (
                    f32::from(b.origin.y),
                    f32::from(b.size.height),
                    f32::from(st.base_handle.max_offset().height),
                    f32::from(off.y),
                    off.x,
                )
            };
            let local_y = f32::from(ev.position.y) - track_top_y;
            if let Some(hit) = thumb_hit_test(local_y, view_h, max_y, offset_y) {
                let grab_offset = match hit {
                    ThumbHit::OnThumb { grab_offset } => grab_offset,
                    ThumbHit::TrackJump {
                        grab_offset,
                        new_offset,
                    } => {
                        handle_down
                            .0
                            .borrow()
                            .base_handle
                            .set_offset(point(cur_x, px(new_offset)));
                        grab_offset
                    }
                };
                on_drag_start(grab_offset, window, cx);
            }
            cx.stop_propagation();
        });

    if dragging {
        Some(
            track.child(
                div()
                    .absolute()
                    .right(px(2.))
                    .top(px(top))
                    .w(px(6.))
                    .h(px(thumb_h))
                    .rounded(t.radius_sm)
                    .bg(t.accent),
            ),
        )
    } else {
        Some(
            track
                .child(
                    div()
                        .absolute()
                        .right(px(2.))
                        .top(px(top))
                        .w(px(3.))
                        .h(px(thumb_h))
                        .rounded(t.radius_sm)
                        .bg(t.line_strong)
                        .group_hover(SCROLLBAR_GROUP, |s| s.opacity(0.)),
                )
                .child(
                    div()
                        .absolute()
                        .right(px(2.))
                        .top(px(top))
                        .w(px(6.))
                        .h(px(thumb_h))
                        .rounded(t.radius_sm)
                        .bg(t.text_dim)
                        .opacity(0.)
                        .group_hover(SCROLLBAR_GROUP, |s| s.opacity(1.)),
                ),
        )
    }
}

pub(in crate::ui) fn scrollbar_geometry(
    view_h: f32,
    max_y: f32,
    offset: f32,
) -> Option<(f32, f32)> {
    if !view_h.is_finite()
        || !max_y.is_finite()
        || !offset.is_finite()
        || max_y <= 1.
        || view_h <= 20.
    {
        return None;
    }
    let max_thumb = view_h * 0.8;
    let thumb_h = (view_h * (view_h / (view_h + max_y))).clamp(24.0_f32.min(max_thumb), max_thumb);
    let top = (-offset).clamp(0., max_y) / max_y * (view_h - thumb_h);
    Some((top, thumb_h))
}

/// Maps a track-local pointer Y coordinate to a clamped GPUI vertical scroll offset (`-max_y..=0.0`).
pub(in crate::ui) fn scrollbar_offset_for_pointer(
    local_y: f32,
    view_h: f32,
    max_y: f32,
    grab_offset: f32,
) -> f32 {
    if !local_y.is_finite()
        || !view_h.is_finite()
        || !max_y.is_finite()
        || !grab_offset.is_finite()
        || max_y <= 1.
        || view_h <= 20.
    {
        return 0.;
    }
    let max_thumb = view_h * 0.8;
    let thumb_h = (view_h * (view_h / (view_h + max_y))).clamp(24.0_f32.min(max_thumb), max_thumb);
    let travel = view_h - thumb_h;
    if !travel.is_finite() || travel <= 1e-4 {
        return 0.;
    }
    let thumb_top = (local_y - grab_offset).clamp(0., travel);
    let ratio = (thumb_top / travel).clamp(0., 1.);
    let offset = -(ratio * max_y);
    if offset == 0. { 0. } else { offset }
}

/// Hit-tests a track-local pointer Y coordinate against the current scrollbar thumb.
pub(in crate::ui) fn thumb_hit_test(
    local_y: f32,
    view_h: f32,
    max_y: f32,
    offset_y: f32,
) -> Option<ThumbHit> {
    if !local_y.is_finite() {
        return None;
    }
    let (top, thumb_h) = scrollbar_geometry(view_h, max_y, offset_y)?;
    if local_y >= top && local_y <= top + thumb_h {
        Some(ThumbHit::OnThumb {
            grab_offset: local_y - top,
        })
    } else {
        let grab_offset = thumb_h * 0.5;
        let new_offset = scrollbar_offset_for_pointer(local_y, view_h, max_y, grab_offset);
        Some(ThumbHit::TrackJump {
            grab_offset,
            new_offset,
        })
    }
}

#[cfg(test)]
mod tests {
    use iris_core::library::Kind;

    use super::{
        ThumbHit, kind_glyph, scrollbar_geometry, scrollbar_offset_for_pointer,
        split_filename_tail, thumb_hit_test,
    };

    #[test]
    fn split_filename_tail_preserves_suffix_and_extension_for_long_cjk_and_ascii_names() {
        assert_eq!(
            split_filename_tail("[4K 60fps] 2026年度冰岛极光航拍粗剪_DirectorCut_v2.mp4"),
            (
                "[4K 60fps] 2026年度冰岛极光航拍粗剪_DirectorCut",
                Some("_v2.mp4")
            )
        );
        assert_eq!(
            split_filename_tail("03-ambient-soundtrack-master-48khz-24bit.wav"),
            ("03-ambient-soundtrack-master-48khz-24", Some("bit.wav"))
        );
        // Multi-byte UTF-8 characters right before `.ext` split strictly on char boundaries.
        assert_eq!(
            split_filename_tail("2026年春季旅行纪录片最终调色母版第02集.mkv"),
            ("2026年春季旅行纪录片最终调色母版第", Some("02集.mkv"))
        );
        // Short filenames and non-extension titles stay intact.
        assert_eq!(
            split_filename_tail("sample_01.mp4"),
            ("sample_01.mp4", None)
        );
        assert_eq!(
            split_filename_tail("NHK World Live"),
            ("NHK World Live", None)
        );
        assert_eq!(kind_glyph(Kind::Photo), crate::assets::Icon::Photo);
    }

    #[test]
    fn short_scroll_tracks_fit_the_thumb_at_both_ends() {
        for view in [20.1, 24., 29.9, 30., 120.] {
            let (top, height) = scrollbar_geometry(view, 100., 0.).unwrap();
            assert_eq!(top, 0.);
            assert!(height > 0. && height <= view * 0.8);
            let (bottom, _) = scrollbar_geometry(view, 100., -100.).unwrap();
            assert!(bottom + height <= view);
        }
        assert!(scrollbar_geometry(f32::NAN, 100., 0.).is_none());
    }

    #[test]
    fn scrollbar_pointer_math_clamps_and_rejects_degenerate_inputs() {
        for bad in [
            scrollbar_offset_for_pointer(f32::NAN, 200., 600., 10.),
            scrollbar_offset_for_pointer(50., f32::INFINITY, 600., 10.),
            scrollbar_offset_for_pointer(50., 200., f32::NEG_INFINITY, 10.),
            scrollbar_offset_for_pointer(50., 200., 600., f32::NAN),
            scrollbar_offset_for_pointer(50., 0., 600., 10.),
            scrollbar_offset_for_pointer(50., 20., 600., 10.),
            scrollbar_offset_for_pointer(50., 200., 1., 10.),
        ] {
            assert_eq!(bad, 0.);
        }

        // view_h=200, max_y=600 -> thumb_h = 200*(200/800) = 50, travel = 150.
        let (top0, thumb_h) = scrollbar_geometry(200., 600., 0.).unwrap();
        assert_eq!(top0, 0.);
        assert!((thumb_h - 50.).abs() < 1e-4);

        assert_eq!(scrollbar_offset_for_pointer(-100., 200., 600., 10.), 0.);
        assert_eq!(scrollbar_offset_for_pointer(10., 200., 600., 10.), 0.);
        assert!((scrollbar_offset_for_pointer(85., 200., 600., 10.) - -300.).abs() < 1e-3);
        assert_eq!(scrollbar_offset_for_pointer(160., 200., 600., 10.), -600.);
        assert_eq!(scrollbar_offset_for_pointer(999., 200., 600., 10.), -600.);
    }

    #[test]
    fn thumb_hit_test_distinguishes_thumb_grab_from_track_jump() {
        assert!(thumb_hit_test(f32::NAN, 200., 600., 0.).is_none());
        assert!(thumb_hit_test(10., 15., 600., 0.).is_none());

        // Thumb at [0, 50] when offset_y=0.
        assert_eq!(
            thumb_hit_test(20., 200., 600., 0.),
            Some(ThumbHit::OnThumb { grab_offset: 20. })
        );
        // Click at bottom of track (local_y=185) centers 50px thumb at top=160 -> clamped to 150 -> -600.
        assert_eq!(
            thumb_hit_test(185., 200., 600., 0.),
            Some(ThumbHit::TrackJump {
                grab_offset: 25.,
                new_offset: -600.,
            })
        );
        // Click in middle of track (local_y=100) centers 50px thumb at top=75 -> ratio 0.5 -> -300.
        match thumb_hit_test(100., 200., 600., 0.) {
            Some(ThumbHit::TrackJump {
                grab_offset,
                new_offset,
            }) => {
                assert!((grab_offset - 25.).abs() < 1e-4);
                assert!((new_offset - -300.).abs() < 1e-3);
            }
            other => panic!("unexpected hit: {other:?}"),
        }
    }
}
