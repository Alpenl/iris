//! Unified virtual-list media/folder rows (`t.row_h`), keyboard focus rings,
//! and interactive draggable virtual scrollbar (callback-only, zero host coupling).

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Div, ElementId, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, SharedString, Stateful, StatefulInteractiveElement, Styled, StyledImage,
    UniformListScrollHandle, Window, div, point, prelude::FluentBuilder, px, relative,
};
use iris_core::library::Kind;
use iris_core::media_uri::MediaUri;
use iris_core::settings::SidebarRowDensity;

use super::{badge_pill, ellipsis_text, ellipsis_text_lines, hstack, icon};
use crate::assets::Icon;
use crate::theme::{SPACE_XS, ThemeFonts, ThemeTokens};

const ROW_GROUP: &str = "media-list-row";

/// GPUI retains a pending press by element ID. A replacement at the same
/// position must not inherit it. Keep paths and URLs out of the ID itself.
pub(in crate::ui) fn media_row_id(list: &'static str, uri: &MediaUri) -> ElementId {
    super::stable_element_id(list, uri)
}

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
pub(in crate::ui) fn with_kb_focus_ring<B: Styled + ParentElement + FluentBuilder>(
    row: B,
    kb_focused: bool,
    t: ThemeTokens,
) -> B {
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
            .child(ellipsis_text(prefix_str).flex_shrink_1())
            .child(div().flex_none().whitespace_nowrap().child(tail_str))
    } else {
        ellipsis_text(title).flex_1().text_size(text_size)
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
        .child(ellipsis_text(label).flex_1())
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
                .when(active, |d| {
                    d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                }),
        )
}

/// Computes the uniform sidebar row height in logical pixels for the active `density`,
/// scaling sidebar lists without mutating global [`ThemeTokens::row_h`].
pub(in crate::ui) fn sidebar_row_height(t: ThemeTokens, density: SidebarRowDensity) -> f32 {
    let base = (f32::from(t.row_h) * density.row_height_multiplier()).round();
    if density.is_comfortable() {
        // Two title lines + the meta line + vertical padding must fit, or long titles'
        // second line slides under the meta row.
        let title_h = (f32::from(t.text_md) * 1.25).ceil() * 2.;
        base.max((title_h + 2. + comfortable_meta_line_h(t) + 10.).ceil())
    } else {
        base
    }
}

/// Fixed line height of the meta row under a comfortable row's title.
fn comfortable_meta_line_h(t: ThemeTokens) -> f32 {
    (f32::from(t.text_xs) * 1.6).round()
}

/// Cover thumbnail `(width, height)` in logical pixels for 2x `Comfortable` media rows (16:9).
pub(in crate::ui) fn comfortable_cover_size(row_h: f32) -> (f32, f32) {
    let thumb_h = (row_h - 12.).max(24.).round();
    let thumb_w = (thumb_h * 16. / 9.).round();
    (thumb_w, thumb_h)
}

/// Folder cover `(width, height)`: portrait art gets a 3:4 slot so posters stay readable,
/// landscape art keeps the 16:9 media slot. `None` means the image is still loading.
fn comfortable_folder_cover_size(row_h: f32, image: Option<(i32, i32)>) -> (f32, f32) {
    let (cover_w, cover_h) = comfortable_cover_size(row_h);
    match image {
        Some((w, h)) if w > h => (cover_w, cover_h),
        _ => ((cover_h * 3. / 4.).round(), cover_h),
    }
}

/// Square icon tile edge length in logical pixels for 2x `Comfortable` rows without cover art.
pub(in crate::ui) fn comfortable_icon_tile_size(row_h: f32) -> f32 {
    (row_h - 20.).clamp(28., 44.).round()
}

/// Keeps the badge outline clear of the subtitle above it.
const FOLDER_ACTION_LINE_GAP: f32 = 2.;

/// Cover state of a folder row. `Loading` reserves the slot so titles do not shift.
pub(in crate::ui) enum FolderCover {
    None,
    Loading,
    Ready(std::sync::Arc<gpui::RenderImage>),
}

pub(in crate::ui) struct FolderRowSpec {
    pub(in crate::ui) is_up: bool,
    pub(in crate::ui) title: SharedString,
    pub(in crate::ui) subtitle: Option<SharedString>,
    pub(in crate::ui) cover: FolderCover,
    pub(in crate::ui) badge: Option<AnyElement>,
    pub(in crate::ui) actions: Vec<AnyElement>,
    pub(in crate::ui) kb_focused: bool,
    pub(in crate::ui) density: SidebarRowDensity,
}

/// Renders a parent (`..`) or child folder row sized for the active sidebar `density`.
/// Comfortable rows keep badge and actions below the title so they never squeeze it.
pub(in crate::ui) fn folder_row(
    id: impl Into<ElementId>,
    spec: FolderRowSpec,
    t: ThemeTokens,
    cx: &App,
) -> Stateful<Div> {
    let glyph = if spec.is_up {
        Icon::ArrowUp
    } else {
        Icon::Folder
    };
    let glyph_color = if spec.is_up { t.text_dim } else { t.accent };
    let mono_font = ThemeFonts::of(cx).mono;
    let row_h = sidebar_row_height(t, spec.density);
    let sub_text = spec.subtitle.filter(|s| !s.is_empty());
    let has_trailing = spec.badge.is_some() || !spec.actions.is_empty();

    let base = div()
        .id(id)
        .relative()
        .h(px(row_h))
        .w_full()
        .flex()
        .items_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(spec.kb_focused, |d| {
            d.bg(t.hover)
                .text_color(t.text)
                .child(kb_focus_ring_overlay(t))
        })
        .when(!spec.kb_focused, |d| {
            d.text_color(t.text_muted)
                .hover(|s| s.bg(t.hover).text_color(t.text))
        })
        .active(|s| s.bg(t.selected));

    if spec.density.is_comfortable() {
        let (slot_w, slot_h) = match &spec.cover {
            FolderCover::None => {
                let tile = comfortable_icon_tile_size(row_h);
                (tile, tile)
            }
            FolderCover::Loading => comfortable_folder_cover_size(row_h, None),
            FolderCover::Ready(image) => {
                let size = image.size(0);
                comfortable_folder_cover_size(row_h, Some((size.width.0, size.height.0)))
            }
        };
        let title_lines = if sub_text.is_some() { 1 } else { 2 };
        base.pl(px(8.))
            .pr(px(12.))
            .py(px(4.))
            .gap(px(10.))
            .child(
                div()
                    .flex_none()
                    .w(px(slot_w))
                    .h(px(slot_h))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(t.radius_sm)
                    .overflow_hidden()
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(t.line)
                    .child(match spec.cover {
                        FolderCover::Ready(image) => gpui::img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover)
                            .into_any_element(),
                        FolderCover::None | FolderCover::Loading => {
                            icon(glyph, IconSize::Md, glyph_color, t).into_any_element()
                        }
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_center()
                    // The action line brings its own gap; three lines leave no room for more.
                    .when(!has_trailing, |d| d.gap(px(2.)))
                    .child(
                        ellipsis_text_lines(spec.title, title_lines)
                            .w_full()
                            .text_size(t.text_md)
                            .line_height(relative(1.25)),
                    )
                    .when_some(sub_text, |d, sub| {
                        d.child(
                            ellipsis_text(sub)
                                .w_full()
                                .font_family(mono_font)
                                .text_size(t.text_xs)
                                .text_color(t.text_faint)
                                .when(has_trailing, |d| {
                                    d.line_height(px(comfortable_meta_line_h(t)))
                                }),
                        )
                    })
                    .when(has_trailing, |d| {
                        d.child(
                            div()
                                .w_full()
                                .mt(px(FOLDER_ACTION_LINE_GAP))
                                .h(px(comfortable_meta_line_h(t)))
                                .flex()
                                .items_center()
                                .children(spec.badge)
                                .child(div().flex_1().min_w(px(0.)))
                                .child(hstack(SPACE_XS).flex_none().children(spec.actions)),
                        )
                    }),
            )
    } else {
        base.pl(px(10.))
            .pr(px(14.))
            .gap(px(8.))
            .child(match spec.cover {
                FolderCover::Ready(image) => gpui::img(image)
                    .flex_none()
                    .size(px(24.))
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element(),
                FolderCover::Loading => div()
                    .flex_none()
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon(glyph, IconSize::Sm, glyph_color, t))
                    .into_any_element(),
                FolderCover::None => icon(glyph, IconSize::Sm, glyph_color, t).into_any_element(),
            })
            .child(ellipsis_text(spec.title).flex_1().text_size(t.text_md))
            // One line cannot hold the subtitle next to badge and actions; the title wins.
            .when_some(sub_text.filter(|_| !has_trailing), |d, sub| {
                d.child(
                    ellipsis_text(sub)
                        .flex_shrink_1()
                        .max_w(px(110.))
                        .font_family(mono_font)
                        .text_size(t.text_xs)
                        .text_color(t.text_faint),
                )
            })
            .when(has_trailing, |d| {
                d.child(
                    hstack(SPACE_XS)
                        .flex_none()
                        .children(spec.badge)
                        .children(spec.actions),
                )
            })
    }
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
    pub(in crate::ui) density: SidebarRowDensity,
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
    let row_h = sidebar_row_height(t, spec.density);
    let progress_fill_color = if spec.is_current {
        t.accent
    } else {
        t.text_faint
    };

    let base = div()
        .id(id)
        .group(ROW_GROUP)
        .relative()
        .h(px(row_h))
        .w_full()
        .flex()
        .items_center()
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
        .active(|s| s.bg(t.selected));

    if spec.density.is_comfortable() {
        let has_thumb = spec.thumbnail.is_some();
        let leading = match spec.thumbnail {
            Some(image) => {
                let (thumb_w, thumb_h) = comfortable_cover_size(row_h);
                div()
                    .relative()
                    .flex_none()
                    .w(px(thumb_w))
                    .h(px(thumb_h))
                    .rounded(t.radius_sm)
                    .overflow_hidden()
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(if spec.is_current { t.accent } else { t.line })
                    .child(
                        gpui::img(image)
                            .size_full()
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                    .when_some(ratio, |d, r| {
                        d.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(2.))
                                .bg(t.line)
                                .child(div().h_full().w(relative(r)).bg(progress_fill_color)),
                        )
                    })
                    .into_any_element()
            }
            None => {
                let tile_sz = comfortable_icon_tile_size(row_h);
                div()
                    .flex_none()
                    .size(px(tile_sz))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(t.radius_sm)
                    .bg(t.window_bg)
                    .border_1()
                    .border_color(if spec.is_current { t.accent } else { t.line })
                    .child(icon(glyph, IconSize::Md, glyph_color, t))
                    .into_any_element()
            }
        };
        let meta_text = spec.meta.filter(|m| !m.is_empty());
        let bottom_row =
            (spec.is_live || meta_text.is_some() || spec.trailing.is_some()).then(|| {
                div()
                    .w_full()
                    .min_w(px(0.))
                    .h(px(comfortable_meta_line_h(t)))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(spec.is_live, |d| d.child(badge_pill("LIVE", true, t, cx)))
                    .child(match meta_text {
                        Some(meta) => ellipsis_text(meta)
                            .flex_1()
                            .font_family(mono_font)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint),
                        None => div().flex_1().min_w(px(0.)),
                    })
                    .when_some(spec.trailing, |d, el| d.child(el))
            });
        let row_progress = (!has_thumb).then_some(ratio).flatten();

        base.pl(px(8.))
            .pr(px(12.))
            .py(px(5.))
            .gap(px(10.))
            .when(spec.is_current, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(6.))
                        .bottom(px(6.))
                        .w(px(2.))
                        .bg(t.accent),
                )
            })
            .child(leading)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(2.))
                    .child(
                        ellipsis_text_lines(spec.title, 2)
                            .w_full()
                            .text_size(t.text_md)
                            .line_height(relative(1.25)),
                    )
                    .children(bottom_row),
            )
            .when_some(row_progress, |d, r| {
                d.child(
                    div()
                        .absolute()
                        .left(px(8.))
                        .right(px(12.))
                        .bottom(px(1.))
                        .h(px(2.))
                        .bg(t.line)
                        .child(div().h_full().w(relative(r)).bg(progress_fill_color)),
                )
            })
    } else {
        base.pl(px(10.))
            .pr(px(14.))
            .gap(px(8.))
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
                None => icon(glyph, IconSize::Sm, glyph_color, t).into_any_element(),
            })
            .child(middle_ellipsis_title(spec.title, t.text_md))
            .when(spec.is_live, |d| d.child(badge_pill("LIVE", true, t, cx)))
            .when_some(
                spec.meta.filter(|m| !m.is_empty() && !spec.is_live),
                |d, meta| {
                    d.child(
                        ellipsis_text(meta)
                            .flex_shrink_1()
                            .max_w(px(110.))
                            .font_family(mono_font)
                            .text_size(t.text_xs)
                            .text_color(t.text_faint),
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
                        .child(div().h_full().w(relative(r)).bg(progress_fill_color)),
                )
            })
    }
}

/// GPUI resolves group hover at paint time, after text has been measured.
/// Fit the title to each available width and paint just one line. The
/// absolute line reserves no space and hidden controls get no mouse handlers.
pub(in crate::ui) fn with_hover_actions(
    row: Stateful<Div>,
    gap: f32,
    title: impl Fn() -> Div,
    metadata: Option<Div>,
    actions: impl IntoElement,
) -> Stateful<Div> {
    let line = || hstack(gap).w_full().child(title());
    row.group(ROW_GROUP).child(
        div()
            .relative()
            .flex_1()
            .min_w(px(0.))
            .child(
                line()
                    .children(metadata)
                    .group_hover(ROW_GROUP, |s| s.invisible()),
            )
            .child(
                line()
                    .absolute()
                    .inset_0()
                    .invisible()
                    .group_hover(ROW_GROUP, |s| s.visible())
                    .child(actions),
            ),
    )
}

/// Trailing favorite star or action on a media row.
pub(in crate::ui) fn row_action_icon(
    id: impl Into<ElementId>,
    glyph: Icon,
    active_accent: bool,
    always_visible: bool,
    t: ThemeTokens,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(t.icon_sm + px(6.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(t.radius_sm)
        .cursor_pointer()
        .when(!always_visible && !active_accent, |d| {
            d.invisible().group_hover(ROW_GROUP, |s| s.visible())
        })
        .hover(|s| s.bg(t.panel))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(icon(
            glyph,
            IconSize::Sm,
            if active_accent { t.accent } else { t.text_dim },
            t,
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

// A pointer grab supersedes keyboard/programmatic reveals, even if the mouse
// is released before the next move. Release the borrow before calling the host.
fn update_scrollbar(
    handle: &UniformListScrollHandle,
    pointer_y: gpui::Pixels,
    grab: Option<f32>,
) -> Option<f32> {
    let mut state = handle.0.borrow_mut();
    let scroll = &state.base_handle;
    let bounds = scroll.bounds();
    let offset = scroll.offset();
    let y = f32::from(pointer_y - bounds.top());
    let h = f32::from(bounds.size.height);
    let max = f32::from(scroll.max_offset().y);
    let (grab, next) = match grab {
        Some(grab) => {
            // A resize or filter change may have removed the track mid-drag.
            if !y.is_finite() || !grab.is_finite() {
                return None;
            }
            scrollbar_geometry(h, max, offset.y.into())?;
            (grab, scrollbar_offset_for_pointer(y, h, max, grab))
        }
        None => match thumb_hit_test(y, h, max, offset.y.into())? {
            ThumbHit::OnThumb { grab_offset } => (grab_offset, offset.y.into()),
            ThumbHit::TrackJump {
                grab_offset,
                new_offset,
            } => (grab_offset, new_offset),
        },
    };
    scroll.set_offset(point(offset.x, px(next)));
    state.deferred_scroll_to_item = None;
    Some(grab)
}

pub(in crate::ui) fn drag_scrollbar(
    handle: &UniformListScrollHandle,
    pointer_y: gpui::Pixels,
    grab_offset: f32,
) {
    update_scrollbar(handle, pointer_y, Some(grab_offset));
}

/// The list is prepainted first. Only then do its current bounds, maximum
/// offset and deferred row reveal agree. Empty tracks have no hitbox.
pub(in crate::ui) fn interactive_scrollbar(
    handle: &UniformListScrollHandle,
    dragging: bool,
    right_inset: f32,
    t: ThemeTokens,
    on_drag_start: impl Fn(f32, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let layout = handle.clone();
    let input = handle.clone();
    gpui::canvas(
        move |bounds, window, _| {
            let state = layout.0.borrow();
            let scroll = &state.base_handle;
            let view = scroll.bounds();
            let (top, height) = scrollbar_geometry(
                view.size.height.into(),
                scroll.max_offset().y.into(),
                scroll.offset().y.into(),
            )?;
            let hit = window.insert_hitbox(bounds, gpui::HitboxBehavior::Normal);
            Some((hit, view.top() + px(top), px(height)))
        },
        move |bounds, track, window, _| {
            let Some((hit, y, height)) = track else {
                return;
            };
            let hovered = hit.is_hovered(window);
            let (width, color) = if dragging {
                (px(6.), t.accent)
            } else if hovered {
                (px(6.), t.text_dim)
            } else {
                (px(3.), t.line_strong)
            };
            let size = gpui::size(width, height);
            let thumb = gpui::Bounds::new(point(bounds.right() - px(2.) - width, y), size);
            let radii = gpui::Corners::all(t.radius_sm).clamp_radii_for_quad_size(size);
            window.paint_quad(gpui::fill(thumb, color).corner_radii(radii));
            window.set_cursor_style(gpui::CursorStyle::PointingHand, &hit);
            if !dragging {
                let view = window.current_view();
                window.on_mouse_event(move |_: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase.capture() && hit.id.is_hovered(window) != hovered {
                        cx.notify(view);
                    }
                });
            }
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase.bubble()
                    && ev.button == MouseButton::Left
                    && hit.id.is_hovered(window)
                    && let Some(grab) = update_scrollbar(&input, ev.position.y, None)
                {
                    on_drag_start(grab, window, cx);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .right(px(right_inset.max(0.)))
    .w(px(10.))
}

/// Jump to the target itself when it lies beyond the measured part of a
/// virtual menu. Summing estimated heights across a long gap can leave the
/// selected row outside the viewport, especially when wrapping to the end.
pub(in crate::ui) fn reveal_menu_row(scroll: &gpui::ListState, item_ix: usize) {
    // The keyboard hint can shrink the viewport between intrinsic measurement
    // and prepaint. Anchor the last row to the final bottom until the user
    // navigates away. GPUI releases this anchor on a wheel or trackpad scroll.
    if item_ix + 1 == scroll.item_count() {
        scroll.set_follow_mode(gpui::FollowMode::Tail);
        return;
    }
    scroll.set_follow_mode(gpui::FollowMode::Normal);
    if scroll.bounds_for_item(item_ix).is_some() {
        scroll.scroll_to_reveal_item(item_ix);
    } else {
        scroll.scroll_to(gpui::ListOffset {
            item_ix,
            ..Default::default()
        });
    }
}

pub(in crate::ui) fn sync_menu_rows(
    scroll: &gpui::ListState,
    len: usize,
    selected: Option<usize>,
    row_h: gpui::Pixels,
) {
    if scroll.item_count() != len {
        // A line that opens in place changes the length; keep what the user was looking at.
        let top = scroll.logical_scroll_top();
        scroll.set_follow_mode(gpui::FollowMode::Normal);
        scroll.reset_with_uniform_height(len, row_h);
        if top.item_ix < len {
            scroll.scroll_to(top);
        }
        if let Some(index) = selected {
            reveal_menu_row(scroll, index);
        }
    }
}

pub(in crate::ui) fn virtual_scroll_indicator(
    scroll: gpui::ListState,
    t: ThemeTokens,
) -> impl IntoElement {
    indicator(
        move || {
            (
                scroll.viewport_bounds(),
                scroll.max_offset_for_scrollbar().y,
                scroll.scroll_px_offset_for_scrollbar().y,
            )
        },
        t,
    )
}

/// Non-interactive position indicator for variable-height, wheel-scrolled panels.
/// Read the handle at paint time so the first frame and resizes use live bounds.
pub(in crate::ui) fn scroll_indicator(
    scroll: gpui::ScrollHandle,
    t: ThemeTokens,
) -> impl IntoElement {
    indicator(
        move || (scroll.bounds(), scroll.max_offset().y, scroll.offset().y),
        t,
    )
}

fn indicator(
    geometry: impl Fn() -> (gpui::Bounds<gpui::Pixels>, gpui::Pixels, gpui::Pixels) + 'static,
    t: ThemeTokens,
) -> impl IntoElement {
    gpui::canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let (view, max, offset) = geometry();
            if let Some((top, height)) = scrollbar_geometry(
                f32::from(view.size.height),
                f32::from(max),
                f32::from(offset),
            ) {
                let thumb = gpui::Bounds::new(
                    point(view.right() - px(4.), view.origin.y + px(top)),
                    gpui::size(px(3.), px(height)),
                );
                window.paint_quad(gpui::fill(thumb, t.text_faint));
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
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
    if !local_y.is_finite() || !grab_offset.is_finite() {
        return 0.;
    }
    let Some((_, thumb_h)) = scrollbar_geometry(view_h, max_y, 0.) else {
        return 0.;
    };
    let travel = view_h - thumb_h;
    let thumb_top = (local_y - grab_offset).clamp(0., travel);
    let offset = -(thumb_top / travel * max_y);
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
    use gpui::{ElementId, Styled, Visibility};
    use iris_core::library::Kind;
    use iris_core::media_uri::MediaUri;
    use iris_core::settings::SidebarRowDensity;

    use super::{
        FOLDER_ACTION_LINE_GAP, ThumbHit, comfortable_cover_size, comfortable_folder_cover_size,
        comfortable_icon_tile_size, comfortable_meta_line_h, kind_glyph, media_row_id,
        row_action_icon, scrollbar_geometry, scrollbar_offset_for_pointer, sidebar_row_height,
        split_filename_tail, thumb_hit_test,
    };
    use crate::assets::Icon;
    use crate::theme::ThemeTokens;

    #[test]
    fn row_ids_follow_the_media_and_keep_urls_out_of_element_names() {
        let uri = MediaUri::HttpUrl("https://example.invalid/play?token=private".into());
        let other = MediaUri::HttpUrl("https://example.invalid/play?token=other".into());
        let id = media_row_id("queue", &uri);
        assert_eq!(id, media_row_id("queue", &uri));
        assert_ne!(id, media_row_id("queue", &other));
        assert_ne!(id, media_row_id("recent", &uri));
        assert!(matches!(id, ElementId::NamedInteger(name, _) if name.as_ref() == "queue"));
    }

    #[test]
    fn hover_only_actions_start_hidden_but_pinned_actions_remain_visible() {
        let t =
            ThemeTokens::resolve_scaled("graphite", None, iris_core::settings::UiSize::Standard);
        for (selected, always_visible) in [(false, false), (true, false), (false, true)] {
            let mut icon = row_action_icon("row-action", Icon::Star, selected, always_visible, t);
            assert_eq!(
                icon.style().visibility.unwrap_or_default(),
                if selected || always_visible {
                    Visibility::Visible
                } else {
                    Visibility::Hidden
                }
            );
        }
    }

    #[test]
    fn sidebar_density_row_and_cover_geometry_scales_cleanly_without_mutating_tokens() {
        let t =
            ThemeTokens::resolve_scaled("graphite", None, iris_core::settings::UiSize::Standard);
        let compact_h = sidebar_row_height(t, SidebarRowDensity::Compact);
        let comfortable_h = sidebar_row_height(t, SidebarRowDensity::Comfortable);
        assert_eq!(compact_h, 28.);
        assert_eq!(comfortable_h, 64.);
        assert_eq!(f32::from(t.row_h), 28.);
        assert_eq!(comfortable_cover_size(comfortable_h), (92., 52.));
        assert_eq!(comfortable_icon_tile_size(comfortable_h), 44.);
        // Posters and still-loading covers share one slot; landscape art keeps 16:9.
        for portrait in [None, Some((640, 853)), Some((500, 500))] {
            assert_eq!(
                comfortable_folder_cover_size(comfortable_h, portrait),
                (39., 52.)
            );
        }
        assert_eq!(
            comfortable_folder_cover_size(comfortable_h, Some((1280, 720))),
            (92., 52.)
        );

        let scaled =
            ThemeTokens::resolve_scaled("graphite", None, iris_core::settings::UiSize::XLarge);
        let scaled_h = sidebar_row_height(scaled, SidebarRowDensity::Comfortable);
        assert!(scaled_h > comfortable_h);
        let (sw, sh) = comfortable_cover_size(scaled_h);
        assert!(sw > sh && sh >= 24.);
        let tile = comfortable_icon_tile_size(scaled_h);
        assert!((28.0..=44.0).contains(&tile));

        // One title line, the subtitle, and the action line fit inside the padded row.
        for size in iris_core::settings::UiSize::ALL {
            let t = ThemeTokens::resolve_scaled("graphite", None, size);
            let content = f32::from(t.text_md) * 1.25
                + comfortable_meta_line_h(t) * 2.
                + FOLDER_ACTION_LINE_GAP;
            let row_h = sidebar_row_height(t, SidebarRowDensity::Comfortable);
            assert!(content <= row_h - 8., "{size:?}: {content} > {row_h} - 8");
        }
    }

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
    fn stale_drag_cannot_cancel_a_reveal_after_the_track_disappears() {
        let handle = gpui::UniformListScrollHandle::new();
        handle.scroll_to_item(7, gpui::ScrollStrategy::Nearest);
        super::drag_scrollbar(&handle, gpui::px(125.), 12.);
        let reveal = handle.0.borrow().deferred_scroll_to_item;
        assert_eq!(reveal.map(|row| row.item_index), Some(7));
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
