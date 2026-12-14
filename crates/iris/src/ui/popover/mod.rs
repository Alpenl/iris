//! Floating menus anchored directly to their trigger buttons (`t.radius_lg`),
//! plus playback mode, playback speed, stream quality variant, workspace presets, and plugin toolbar overflow popovers.
//!
//! All popovers derive both rendered rows and keyboard navigation entries (including
//! direct DOM `scroll_child` indices) from the same [`PopoverModel`] sequence so visual order,
//! labels, actions, and scroll targets cannot drift.

mod more;
pub(in crate::ui) mod presets;
mod tracks;

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::locale::UiLocale;
use iris_core::player::SPEED_STEPS;
use iris_core::settings::{OnEof, Side};

use super::WindowShell;
use super::actions::{
    AddTimeMarker, ClearAbLoop, CycleAbLoop, FitImage, FrameBack, FrameForward, JumpToTime,
    RotateCw, TakeScreenshot, ToggleFavorite, ToggleFilmstrip, ToggleHFlip, ToggleImageSize,
    ToggleInfo, ToggleMute, ToggleSlideshow, ToggleVFlip,
};
use super::controls::playback_mode_icon;
use super::kit::list_row::{select_row, with_kb_focus_ring};
use super::kit::modal::menu_divider;
use super::kit::{ellipsis_text, icon, tip};
use super::nav::ListCursor;
use super::plugin_ui::overlay::resolve_overlay_color;
use super::plugin_ui::plugin_icon_svg;
use super::state::PopoverKind;
use super::strings::settings::media::on_eof_label;
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum PopoverAction {
    ToggleSubtitles,
    SelectSubtitle(i64),
    LoadExternalSubtitle,
    SelectAudioTrack(i64),
    SelectAudioDevice {
        name: String,
        osd_label: String,
    },
    SetSpeed(f64),
    SetPhotoScale(f64),
    KeepPhotoView,
    ComparePhotos,
    Gallery,
    SetPlaybackMode(OnEof),
    SelectVariant {
        id: String,
        label: String,
    },
    PluginToolbar {
        plugin_id: String,
        action_id: String,
    },
    OpenPopover(PopoverKind),
    ToggleMute,
    ToggleFavorite,
    FitImage,
    FitPhotoWidth,
    ToggleImageSize,
    ToggleFilmstrip,
    ToggleSlideshow,
    ShuffleSlideshow,
    RotateCw,
    ToggleHFlip,
    ToggleVFlip,
    JumpToTime,
    AddTimeMarker,
    CycleAbLoop,
    ClearAbLoop,
    FrameBack,
    FrameForward,
    TakeScreenshot,
    ToggleInfo,
    SelectChapter(usize),
    ActivatePreset(String),
    SaveNewPreset,
    UpdateActivePreset(String),
    ReapplyActivePreset,
    ManagePresets,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PopoverEntry {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    pub(super) scroll_child: Option<usize>,
}

pub(super) struct FixedAction<A> {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    pub(super) row: A,
}

pub(super) enum ScrollNode<S, A> {
    Static(S),
    Action {
        label: SharedString,
        action: PopoverAction,
        row: A,
    },
}

pub(super) struct RenderAction<A> {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    pub(super) kb_focused: bool,
    pub(super) row: A,
}

pub(super) enum RenderScrollNode<S, A> {
    Static(S),
    Action(RenderAction<A>),
}

pub(super) struct PopoverRenderParts<S, A> {
    pub(super) leading: Vec<RenderAction<A>>,
    pub(super) scroll: Vec<RenderScrollNode<S, A>>,
    pub(super) trailing: Vec<RenderAction<A>>,
}

/// Single source of truth for a popover's fixed actions, scrollable DOM children, and
/// keyboard navigation entries.
///
/// Separate `S` (non-interactive static block) and `A` (interactive row) type parameters let the
/// compiler statically enforce exhaustive matching with zero `unreachable!()` branches.
/// Entry order is strictly `leading_fixed -> Action nodes in scroll_nodes -> trailing_fixed`,
/// and every scrolled `Action` automatically receives `scroll_child = Some(dom_index)` matching
/// its exact index in `scroll_nodes`.
pub(super) struct PopoverModel<S, A> {
    pub(super) leading_fixed: Vec<FixedAction<A>>,
    pub(super) scroll_nodes: Vec<ScrollNode<S, A>>,
    pub(super) trailing_fixed: Vec<FixedAction<A>>,
}

impl<S, A> PopoverModel<S, A> {
    pub(super) fn scroll_only(scroll_nodes: Vec<ScrollNode<S, A>>) -> Self {
        Self {
            leading_fixed: Vec::new(),
            scroll_nodes,
            trailing_fixed: Vec::new(),
        }
    }

    pub(super) fn entries(&self) -> Vec<PopoverEntry> {
        let mut out = Vec::new();
        for item in &self.leading_fixed {
            out.push(PopoverEntry {
                label: item.label.clone(),
                action: item.action.clone(),
                scroll_child: None,
            });
        }
        for (dom_ix, node) in self.scroll_nodes.iter().enumerate() {
            if let ScrollNode::Action { label, action, .. } = node {
                out.push(PopoverEntry {
                    label: label.clone(),
                    action: action.clone(),
                    scroll_child: Some(dom_ix),
                });
            }
        }
        for item in &self.trailing_fixed {
            out.push(PopoverEntry {
                label: item.label.clone(),
                action: item.action.clone(),
                scroll_child: None,
            });
        }
        out
    }

    pub(super) fn entry_count(&self) -> usize {
        self.leading_fixed.len()
            + self
                .scroll_nodes
                .iter()
                .filter(|node| matches!(node, ScrollNode::Action { .. }))
                .count()
            + self.trailing_fixed.len()
    }

    pub(super) fn entry_label_at(&self, index: usize) -> Option<&SharedString> {
        if index < self.leading_fixed.len() {
            return Some(&self.leading_fixed[index].label);
        }
        let mut rem = index - self.leading_fixed.len();
        for node in &self.scroll_nodes {
            if let ScrollNode::Action { label, .. } = node {
                if rem == 0 {
                    return Some(label);
                }
                rem -= 1;
            }
        }
        self.trailing_fixed.get(rem).map(|item| &item.label)
    }

    pub(super) fn into_render_parts(self, focused_ix: Option<usize>) -> PopoverRenderParts<S, A> {
        let focused_ix = ListCursor::clamp(focused_ix, self.entry_count());
        let mut next_ix = 0usize;
        let mut take_focus = || {
            let focused = focused_ix == Some(next_ix);
            next_ix += 1;
            focused
        };
        let leading = self
            .leading_fixed
            .into_iter()
            .map(|item| RenderAction {
                label: item.label,
                action: item.action,
                kb_focused: take_focus(),
                row: item.row,
            })
            .collect();
        let scroll = self
            .scroll_nodes
            .into_iter()
            .map(|node| match node {
                ScrollNode::Static(row) => RenderScrollNode::Static(row),
                ScrollNode::Action { label, action, row } => {
                    RenderScrollNode::Action(RenderAction {
                        label,
                        action,
                        kb_focused: take_focus(),
                        row,
                    })
                }
            })
            .collect();
        let trailing = self
            .trailing_fixed
            .into_iter()
            .map(|item| RenderAction {
                label: item.label,
                action: item.action,
                kb_focused: take_focus(),
                row: item.row,
            })
            .collect();
        PopoverRenderParts {
            leading,
            scroll,
            trailing,
        }
    }
}

enum NeverStatic {}

struct ValueRow {
    index: usize,
    active: bool,
}

struct PlaybackModeRow {
    mode: OnEof,
    active: bool,
}

enum VariantStatic {
    Empty,
}

struct VariantRow {
    index: usize,
    active: bool,
}

/// Both More (the whole slot is hidden) and +N (some badges fit) use the
/// same keyboard action and visual row, including non-interactive badges.
struct PluginStatusRow {
    plugin_id: String,
    badge: iris_api::StatusBadge,
}

impl PluginStatusRow {
    fn into_node<S, A>(
        self,
        read_only: impl FnOnce(Self) -> S,
        clickable: impl FnOnce(Self) -> A,
    ) -> ScrollNode<S, A> {
        if let Some(action_id) = self.badge.action_id.clone() {
            ScrollNode::Action {
                label: self.badge.text.clone().into(),
                action: PopoverAction::PluginToolbar {
                    plugin_id: self.plugin_id.clone(),
                    action_id,
                },
                row: clickable(self),
            }
        } else {
            ScrollNode::Static(read_only(self))
        }
    }

    fn render(
        self,
        model: &Entity<WindowShell>,
        action: Option<(PopoverAction, bool)>,
        t: ThemeTokens,
        cx: &App,
    ) -> AnyElement {
        let loc = model.read(cx).ui_locale();
        let pid = &self.plugin_id;
        let badge = &self.badge;
        let custom_col = badge
            .color
            .as_ref()
            .map(|c| resolve_overlay_color(c, 1.0, t));
        let dot_col = custom_col.unwrap_or(if badge.accent { t.accent } else { t.text_faint });
        let text_col = custom_col.unwrap_or(if badge.accent { t.text } else { t.text_muted });
        let tip_str = badge.tooltip.clone().unwrap_or_else(|| {
            format!(
                "{} · {} ({pid})",
                loc.pick("插件状态", "Plugin Status"),
                badge.text
            )
        });
        let stable_id = SharedString::from(format!("plugin-st-ov:{pid}:{}", badge.id));
        let row = div()
            .id(stable_id)
            .h(t.row_h)
            .w_full()
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(t.radius_sm)
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .text_color(text_col)
            .tooltip(tip(tip_str, None))
            .child(div().flex_none().size(px(6.)).bg(dot_col))
            .child(ellipsis_text(badge.text.clone()).flex_1());
        let Some((action, focused)) = action else {
            return row.cursor_default().into_any_element();
        };
        #[cfg(any(debug_assertions, feature = "devtools"))]
        let row = row.when_some(badge.action_id.as_deref(), |row, id| {
            row.relative().child(super::chrome::plugin_button_probe(
                &model.read(cx).chrome.probes.status_buttons,
                pid,
                &badge.id,
                id,
            ))
        });
        with_kb_focus_ring(
            row.cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .active(|s| s.bg(t.selected))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
            focused,
            t,
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.execute_popover_action(action.clone(), w, cx);
        }))
        .into_any_element()
    }
}

enum PluginOverflowStatic {
    Header(&'static str),
    Divider,
    ReadOnlyStatus(PluginStatusRow),
    Empty,
}

enum PluginOverflowAction {
    Toolbar {
        plugin_id: String,
        button: iris_api::ToolbarButton,
    },
    Status(PluginStatusRow),
}

pub(super) fn popover_header(
    title: &'static str,
    hint: Option<SharedString>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .w_full()
        .min_h(px((f32::from(t.control_h_sm) + 6.).max(28.)))
        .flex_none()
        .px(px(10.))
        .py(px(3.))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .border_b_1()
        .border_color(t.line)
        .child(
            ellipsis_text(title)
                .flex_1()
                .text_size(t.text_sm)
                .text_color(t.text_dim),
        )
        .when_some(hint, |d, hint| {
            d.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.text_faint)
                    .child(hint),
            )
        })
}

fn build_speed_model(m: &WindowShell) -> PopoverModel<NeverStatic, ValueRow> {
    let current = m.playback_view().state().speed;
    let nodes = SPEED_STEPS
        .iter()
        .copied()
        .enumerate()
        .map(|(index, speed)| ScrollNode::Action {
            label: format!("{speed:.2}×").into(),
            action: PopoverAction::SetSpeed(speed),
            row: ValueRow {
                index,
                active: (current - speed).abs() < 0.02,
            },
        })
        .collect();
    PopoverModel::scroll_only(nodes)
}

fn build_photo_zoom_model(m: &WindowShell) -> PopoverModel<NeverStatic, ValueRow> {
    let fit = m.photo_fits_window();
    let width = m.active().image.fits_width();
    let mut nodes = vec![ScrollNode::Action {
        label: m.ui_locale().pick("适应窗口", "Fit to Window").into(),
        action: PopoverAction::FitImage,
        row: ValueRow {
            index: 0,
            active: fit,
        },
    }];
    let current = m.photo_pixel_scale(m.photo_backing_scale());
    for percent in [25, 50, 100, 200, 400, 800] {
        let scale = f64::from(percent) / 100.;
        if m.photo_view_at_scale(scale).is_none() {
            continue;
        }
        let label = if percent == 100 {
            "100% · 1:1".to_owned()
        } else {
            format!("{percent}%")
        };
        nodes.push(ScrollNode::Action {
            label: label.into(),
            action: PopoverAction::SetPhotoScale(scale),
            row: ValueRow {
                index: nodes.len(),
                active: !fit && !width && current.is_some_and(|s| (s - scale).abs() < 1e-9),
            },
        });
    }
    let loc = m.ui_locale();
    for (label, action, active, available) in [
        (
            loc.pick("适应宽度", "Fit to Width"),
            PopoverAction::FitPhotoWidth,
            width,
            m.photo_view_at_width().is_some(),
        ),
        (
            loc.pick("照片图库", "Photo Gallery"),
            PopoverAction::Gallery,
            m.gallery_open(),
            m.can_open_gallery(),
        ),
        (
            loc.pick("保持缩放和位置", "Keep Zoom & Pan"),
            PopoverAction::KeepPhotoView,
            m.photos.keep_view,
            true,
        ),
        (
            loc.pick("并排比较", "Compare Photos"),
            PopoverAction::ComparePhotos,
            m.photos.comparing(),
            m.photos.comparing() || m.can_compare_photos(),
        ),
    ] {
        if available {
            nodes.push(ScrollNode::Action {
                label: label.into(),
                action,
                row: ValueRow {
                    index: nodes.len(),
                    active,
                },
            });
        }
    }
    PopoverModel::scroll_only(nodes)
}

fn build_playback_mode_model(m: &WindowShell) -> PopoverModel<NeverStatic, PlaybackModeRow> {
    let loc = m.ui_locale();
    let current = m.app.effective_playback_mode();
    let in_queue = m.app.is_queue_active_for_current();
    let nodes = OnEof::ALL
        .into_iter()
        .map(|mode| {
            let label = if in_queue && mode == OnEof::Pause {
                loc.pick("本曲播完暂停", "Pause After Current")
            } else {
                on_eof_label(loc, mode)
            };
            ScrollNode::Action {
                label: label.into(),
                action: PopoverAction::SetPlaybackMode(mode),
                row: PlaybackModeRow {
                    mode,
                    active: current == mode,
                },
            }
        })
        .collect();
    PopoverModel::scroll_only(nodes)
}

fn build_variants_model(m: &WindowShell) -> PopoverModel<VariantStatic, VariantRow> {
    let (variants, active_var) = match m.plugins().active_stream_meta() {
        Some(meta) => (meta.variants.clone(), meta.active_variant.clone()),
        None => (Vec::new(), None),
    };
    if variants.is_empty() {
        return PopoverModel::scroll_only(vec![ScrollNode::Static(VariantStatic::Empty)]);
    }
    let nodes = variants
        .into_iter()
        .enumerate()
        .map(|(index, v)| {
            let active = match active_var.as_deref() {
                Some(cur) => cur == v.id,
                None => index == 0,
            };
            ScrollNode::Action {
                label: v.label.clone().into(),
                action: PopoverAction::SelectVariant {
                    id: v.id,
                    label: v.label,
                },
                row: VariantRow { index, active },
            }
        })
        .collect();
    PopoverModel::scroll_only(nodes)
}

fn build_plugin_overflow_model_from_items(
    toolbar_items: Vec<(String, iris_api::ToolbarButton)>,
    status_items: Vec<(String, iris_api::StatusBadge)>,
    loc: UiLocale,
) -> (
    &'static str,
    PopoverModel<PluginOverflowStatic, PluginOverflowAction>,
) {
    let has_tb = !toolbar_items.is_empty();
    let has_st = !status_items.is_empty();
    let has_both = has_tb && has_st;

    let header_title = match (has_tb, has_st) {
        (true, true) => loc.pick("更多插件操作与状态", "More Plugin Actions & Status"),
        (false, true) => loc.pick("插件状态", "Plugin Status"),
        _ => loc.pick("更多插件操作", "More Plugin Actions"),
    };

    let mut nodes: Vec<ScrollNode<PluginOverflowStatic, PluginOverflowAction>> = Vec::new();
    if has_tb {
        if has_both {
            nodes.push(ScrollNode::Static(PluginOverflowStatic::Header(
                loc.pick("工具栏操作", "Toolbar Actions"),
            )));
        }
        for (plugin_id, button) in toolbar_items {
            nodes.push(ScrollNode::Action {
                label: button.label.clone().into(),
                action: PopoverAction::PluginToolbar {
                    plugin_id: plugin_id.clone(),
                    action_id: button.action_id.clone(),
                },
                row: PluginOverflowAction::Toolbar { plugin_id, button },
            });
        }
    }
    if has_both {
        nodes.push(ScrollNode::Static(PluginOverflowStatic::Divider));
    }
    if has_st {
        if has_both {
            nodes.push(ScrollNode::Static(PluginOverflowStatic::Header(
                loc.pick("插件状态", "Plugin Status"),
            )));
        }
        for (plugin_id, badge) in status_items {
            nodes.push(PluginStatusRow { plugin_id, badge }.into_node(
                PluginOverflowStatic::ReadOnlyStatus,
                PluginOverflowAction::Status,
            ));
        }
    }
    if nodes.is_empty() {
        nodes.push(ScrollNode::Static(PluginOverflowStatic::Empty));
    }
    (header_title, PopoverModel::scroll_only(nodes))
}

// Hidden groups already live in More and must not leak into another slot's +N.
fn inline_plugin_overflow<T: Clone>(
    items: Vec<(&str, &T)>,
    inline: Option<usize>,
) -> Vec<(String, T)> {
    let Some(visible) = inline else {
        return Vec::new();
    };
    items
        .into_iter()
        .skip(visible)
        .map(|(pid, item)| (pid.to_owned(), item.clone()))
        .collect()
}

fn build_plugin_overflow_model(
    m: &WindowShell,
    window: &Window,
) -> (
    &'static str,
    PopoverModel<PluginOverflowStatic, PluginOverflowAction>,
) {
    let layout = m.current_dock_visibility(window);
    let toolbar_items = inline_plugin_overflow(
        m.visible_toolbar_buttons(),
        layout.and_then(|v| v.toolbar_inline),
    );
    let status_items = inline_plugin_overflow(
        m.visible_status_badges(),
        layout.and_then(|v| v.status_inline),
    );
    build_plugin_overflow_model_from_items(toolbar_items, status_items, m.ui_locale())
}

fn kb_bar_from_model<S, A>(
    focused_ix: Option<usize>,
    model: &PopoverModel<S, A>,
) -> Option<(usize, usize, SharedString)> {
    focused_ix?;
    let len = model.entry_count();
    let ix = ListCursor::clamp(focused_ix, len)?;
    let label = model.entry_label_at(ix)?.clone();
    Some((ix, len, label))
}

/// Clamps an anchored popover's horizontal `left` coordinate inside `player_span` (when a docked
/// sidebar is open and the player pane is wide enough) so bottom-dock popovers (`⋯ More`, `Speed`,
/// `Audio`, `Subtitles`) never bleed across the sidebar divider.
pub(in crate::ui) fn clamp_popover_left(
    vw: f32,
    pop_w: f32,
    anchor_cx: f32,
    player_span: Option<(f32, f32)>,
) -> f32 {
    if let Some((span_l, span_r)) = player_span {
        let min_l = span_l + 8.;
        let max_l = span_r - pop_w - 8.;
        if max_l >= min_l {
            return (anchor_cx - pop_w * 0.5).clamp(min_l, max_l);
        }
    }
    let max_l = (vw - pop_w - 8.).max(8.);
    (anchor_cx - pop_w * 0.5).clamp(8., max_l)
}

pub(super) fn render_popover(
    model: &Entity<WindowShell>,
    kind: PopoverKind,
    fullscreen: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let focused_ix = m.overlays.popover_index;
    let pop_scale = t.ui_scale.max(1.0);

    let base_pop_w: f32 = (match kind {
        PopoverKind::Speed | PopoverKind::PhotoZoom => 172.,
        PopoverKind::Variants => 204.,
        PopoverKind::PlaybackMode => 216.,
        PopoverKind::PluginOverflow => 236.,
        PopoverKind::More => 276.,
        PopoverKind::Presets => 286.,
        PopoverKind::Subtitles | PopoverKind::Audio => 284.,
    } * pop_scale)
        .round();
    let base_max_h: f32 = (match kind {
        PopoverKind::More | PopoverKind::Audio | PopoverKind::Presets => 440.,
        PopoverKind::Subtitles => 400.,
        PopoverKind::PluginOverflow => 320.,
        _ => 360.,
    } * pop_scale)
        .round();

    let win_sz = window.viewport_size();
    let vw = f32::from(win_sz.width);
    let vh = f32::from(win_sz.height);
    let docked_sidebar_w = m
        .docked_sidebar_open()
        .then(|| m.effective_sidebar_width_for(vw, false));
    let dir_side = m.settings().directory_side;
    let pop_w = base_pop_w.min((vw - 16.).max(140.));

    let anchor = if kind == PopoverKind::PluginOverflow && m.plugin_ui.overflow_from_status {
        m.plugin_ui
            .status_overflow_anchor
            .get()
            .or_else(|| m.popover_anchor(kind))
    } else {
        m.popover_anchor(kind).or_else(|| {
            (kind == PopoverKind::PluginOverflow)
                .then(|| m.plugin_ui.status_overflow_anchor.get())
                .flatten()
        })
    };
    let is_top_anchored = kind == PopoverKind::Presets
        || anchor.is_some_and(|ab| {
            let center_y = f32::from(ab.origin.y) + f32::from(ab.size.height) * 0.5;
            center_y < vh * 0.5
        });
    let player_span = (!is_top_anchored)
        .then_some(docked_sidebar_w)
        .flatten()
        .map(|sb_w| match dir_side {
            Side::Left => (sb_w, vw),
            Side::Right => (0., (vw - sb_w).max(0.)),
        });
    let left_px = anchor.map(|ab| {
        if kind == PopoverKind::Presets {
            let right = f32::from(ab.origin.x) + f32::from(ab.size.width);
            (right - pop_w).clamp(8., (vw - pop_w - 8.).max(8.))
        } else {
            let btn_cx = f32::from(ab.origin.x) + f32::from(ab.size.width) * 0.5;
            clamp_popover_left(vw, pop_w, btn_cx, player_span)
        }
    });
    let (margin_v, max_h) = if is_top_anchored {
        let top = anchor.map_or_else(
            || {
                if fullscreen {
                    FLOAT_GAP
                } else {
                    f32::from(t.titlebar_h) + 6.
                }
            },
            |ab| (f32::from(ab.origin.y) + f32::from(ab.size.height) + 6.).max(8.),
        );
        (top, base_max_h.min((vh - top - 8.).max(96.)))
    } else {
        let pres = m.shell_presentation();
        let floating_offset = if pres.has_media {
            pres.floating_dock.margin_bottom
        } else {
            0.
        };
        let bottom = anchor.map_or_else(
            || m.effective_dock_height(t).max(f32::from(t.dock_h)) + floating_offset + 8.,
            |ab| (vh - f32::from(ab.origin.y) + 6.).max(8.),
        );
        (bottom, base_max_h.min((vh - bottom - 8.).max(96.)))
    };

    let (content, kb_bar) = match kind {
        PopoverKind::Subtitles => {
            let sub_model = tracks::build_sub_model(m);
            let kb = kb_bar_from_model(focused_ix, &sub_model);
            (
                tracks::render_sub_popover(model, sub_model, t, cx).into_any_element(),
                kb,
            )
        }
        PopoverKind::Audio => {
            let audio_model = tracks::build_audio_model(m);
            let kb = kb_bar_from_model(focused_ix, &audio_model);
            (
                tracks::render_audio_popover(model, audio_model, t, cx).into_any_element(),
                kb,
            )
        }
        PopoverKind::Speed | PopoverKind::PhotoZoom => (
            render_value_popover(model, kind, t, cx).into_any_element(),
            None,
        ),
        PopoverKind::PlaybackMode => {
            let mode_model = build_playback_mode_model(m);
            (
                render_playback_mode_popover(model, mode_model, t, cx).into_any_element(),
                None,
            )
        }
        PopoverKind::More => {
            let (is_visual, more_model) = more::build_more_model(m, window);
            let kb = kb_bar_from_model(focused_ix, &more_model);
            (
                more::render_more_popover(model, is_visual, more_model, t, cx).into_any_element(),
                kb,
            )
        }
        PopoverKind::Variants => {
            let variants_model = build_variants_model(m);
            (
                render_variants_popover(model, variants_model, t, cx).into_any_element(),
                None,
            )
        }
        PopoverKind::PluginOverflow => {
            let (header_title, overflow_model) = build_plugin_overflow_model(m, window);
            (
                render_plugin_overflow_popover(model, header_title, overflow_model, t, cx)
                    .into_any_element(),
                None,
            )
        }
        PopoverKind::Presets => {
            let presets_model = presets::build_presets_model(m);
            let kb = kb_bar_from_model(focused_ix, &presets_model);
            (
                presets::render_presets_popover(model, presets_model, t, cx).into_any_element(),
                kb,
            )
        }
    };

    let mut base = div()
        .id("popover")
        .occlude()
        .absolute()
        .w(px(pop_w))
        .max_h(px(max_h))
        .overflow_hidden()
        .flex()
        .flex_col()
        .rounded(t.radius_lg)
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(content)
        .when_some(kb_bar, |d, (ix, total, label)| {
            d.child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(10.))
                    .py(px(5.))
                    .bg(t.hover)
                    .border_t_1()
                    .border_color(t.accent)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        ellipsis_text(format!("▸ {label}"))
                            .flex_1()
                            .text_size(t.text_sm)
                            .text_color(t.text),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_family(ThemeFonts::of(cx).mono)
                            .text_size(t.text_xs)
                            .text_color(t.accent)
                            .child(format!("{}/{total} · Enter", ix + 1)),
                    ),
            )
        });

    let panel = if is_top_anchored {
        base = base.top(px(margin_v));
        if let Some(left) = left_px {
            base.left(px(left))
        } else {
            base.right(px(if fullscreen { FLOAT_GAP } else { 12. }))
        }
    } else {
        base = base.bottom(px(margin_v));
        if let Some(left) = left_px {
            base.left(px(left))
        } else {
            let fallback_right = match (docked_sidebar_w, dir_side) {
                (Some(sb_w), Side::Right) if vw - sb_w >= pop_w + 20. => sb_w + 12.,
                _ => 12.,
            };
            base.right(px(fallback_right))
        }
    };

    div()
        .id("popover-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, window, cx| {
                this.dismiss_popover(cx);
                this.reconcile_input_focus(window, cx);
                this.reconcile_dock_hover(window, cx);
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, |this, _, window, cx| {
                this.dismiss_popover(cx);
                this.reconcile_input_focus(window, cx);
                this.reconcile_dock_hover(window, cx);
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(panel)
}

impl WindowShell {
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) fn photo_width_menu_index(&self) -> Option<usize> {
        if self.overlays.popover != Some(PopoverKind::PhotoZoom) {
            return None;
        }
        build_photo_zoom_model(self)
            .entries()
            .iter()
            .position(|entry| entry.action == PopoverAction::FitPhotoWidth)
    }

    pub(super) fn dismiss_popover(&mut self, cx: &mut Context<Self>) {
        self.overlays.popover = None;
        self.overlays.popover_index = None;
        self.touch_dock_if_visible(cx);
    }

    fn popover_entries(&self, kind: PopoverKind, window: &Window) -> Vec<PopoverEntry> {
        match kind {
            PopoverKind::Subtitles => tracks::build_sub_model(self).entries(),
            PopoverKind::Audio => tracks::build_audio_model(self).entries(),
            PopoverKind::Speed => build_speed_model(self).entries(),
            PopoverKind::PhotoZoom => build_photo_zoom_model(self).entries(),
            PopoverKind::PlaybackMode => build_playback_mode_model(self).entries(),
            PopoverKind::Variants => build_variants_model(self).entries(),
            PopoverKind::PluginOverflow => build_plugin_overflow_model(self, window).1.entries(),
            PopoverKind::More => more::build_more_model(self, window).1.entries(),
            PopoverKind::Presets => presets::build_presets_model(self).entries(),
        }
    }

    pub(super) fn execute_popover_action(
        &mut self,
        action: PopoverAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            PopoverAction::ToggleSubtitles => {
                let out = self.app.playback_mut().toggle_subtitles();
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectSubtitle(id) => {
                let out = self.app.playback_mut().select_subtitle(id);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::LoadExternalSubtitle => {
                self.dismiss_popover(cx);
                self.notify_ui(cx);
                self.prompt_load_subtitles(cx);
            }
            PopoverAction::SelectAudioTrack(id) => {
                let out = self.app.playback_mut().select_audio(id);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectAudioDevice { name, osd_label } => {
                let loc = self.ui_locale();
                let (out, wb) = self.app.set_audio_device(name);
                self.apply_playback_action(out, cx);
                self.dismiss_popover(cx);
                self.show_osd(
                    format!("{} · {osd_label}", loc.pick("音频输出", "Audio Output")),
                    cx,
                );
                self.apply_workbench_changes(wb, None, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SetSpeed(speed) => {
                let out = self.app.playback_mut().set_speed(speed);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::KeepPhotoView => {
                self.dismiss_popover(cx);
                self.toggle_keep_photo_view(cx);
            }
            PopoverAction::Gallery => {
                self.dismiss_popover(cx);
                self.toggle_gallery(cx);
            }
            PopoverAction::ComparePhotos => {
                self.dismiss_popover(cx);
                self.toggle_photo_compare(cx);
            }
            PopoverAction::SetPhotoScale(scale) => {
                self.dismiss_popover(cx);
                if let Some(view) = self.photo_view_at_scale(scale) {
                    let previous = self.active().image;
                    self.active_mut().image = view;
                    self.apply_image_change(previous, cx);
                }
                self.notify_ui(cx);
            }
            PopoverAction::SetPlaybackMode(mode) => {
                self.dismiss_popover(cx);
                self.apply_playback_mode_selection(mode, Some(window), cx);
            }
            PopoverAction::SelectVariant { id, label } => {
                let loc = self.ui_locale();
                self.switch_stream_variant(&id, cx);
                self.show_osd(format!("{} · {label}", loc.pick("清晰度", "Quality")), cx);
                self.notify_ui(cx);
            }
            PopoverAction::PluginToolbar {
                plugin_id,
                action_id,
            } => {
                self.dismiss_popover(cx);
                self.invoke_plugin_action(&plugin_id, &action_id, window, cx);
            }
            PopoverAction::OpenPopover(target) => {
                self.overlays.popover = Some(target);
                self.overlays.popover_index = None;
                self.overlays.reset_menu_scroll();
                self.notify_ui(cx);
            }
            PopoverAction::ToggleMute => self.toggle_mute(&ToggleMute, window, cx),
            PopoverAction::ToggleFavorite => self.toggle_favorite(&ToggleFavorite, window, cx),
            PopoverAction::FitImage => {
                self.dismiss_popover(cx);
                self.fit_image(&FitImage, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::FitPhotoWidth => {
                self.dismiss_popover(cx);
                if let Some(view) = self.photo_view_at_width() {
                    self.app.playback_mut().take_pending_photo_actual();
                    let previous = self.active().image;
                    self.active_mut().image = view;
                    self.apply_image_change(previous, cx);
                }
                self.notify_ui(cx);
            }
            PopoverAction::ToggleImageSize => {
                self.toggle_image_size(&ToggleImageSize, window, cx);
            }
            PopoverAction::ToggleFilmstrip => self.toggle_filmstrip(&ToggleFilmstrip, window, cx),
            PopoverAction::ShuffleSlideshow => {
                self.dismiss_popover(cx);
                self.toggle_slideshow_shuffle(cx);
            }
            PopoverAction::ToggleSlideshow => {
                self.dismiss_popover(cx);
                self.toggle_slideshow(&ToggleSlideshow, window, cx);
            }
            PopoverAction::RotateCw => self.rotate_cw(&RotateCw, window, cx),
            PopoverAction::ToggleHFlip => self.toggle_hflip(&ToggleHFlip, window, cx),
            PopoverAction::ToggleVFlip => self.toggle_vflip(&ToggleVFlip, window, cx),
            PopoverAction::JumpToTime => {
                self.dismiss_popover(cx);
                self.jump_to_time(&JumpToTime, window, cx);
            }
            PopoverAction::AddTimeMarker => {
                self.dismiss_popover(cx);
                self.add_time_marker(&AddTimeMarker, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::CycleAbLoop => {
                self.dismiss_popover(cx);
                self.cycle_ab_loop(&CycleAbLoop, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ClearAbLoop => {
                self.dismiss_popover(cx);
                self.clear_ab_loop(&ClearAbLoop, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::FrameBack => {
                self.dismiss_popover(cx);
                self.frame_back(&FrameBack, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::FrameForward => {
                self.dismiss_popover(cx);
                self.frame_forward(&FrameForward, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::TakeScreenshot => {
                self.dismiss_popover(cx);
                self.take_screenshot(&TakeScreenshot, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ToggleInfo => {
                self.dismiss_popover(cx);
                self.toggle_info(&ToggleInfo, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectChapter(i) => {
                let out = self.app.playback_mut().select_chapter(i);
                self.dismiss_popover(cx);
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ActivatePreset(id) => {
                self.dismiss_popover(cx);
                self.activate_preset(&id, Some(window), cx);
            }
            PopoverAction::SaveNewPreset => {
                self.dismiss_popover(cx);
                self.open_save_preset_dialog(window, cx);
            }
            PopoverAction::UpdateActivePreset(id) => {
                self.dismiss_popover(cx);
                self.update_preset_from_current(&id, Some(window), cx);
            }
            PopoverAction::ReapplyActivePreset => {
                self.dismiss_popover(cx);
                self.reapply_active_preset(Some(window), cx);
            }
            PopoverAction::ManagePresets => {
                self.dismiss_popover(cx);
                self.open_presets_settings(window, cx);
            }
        }
        self.reconcile_input_focus(window, cx);
    }

    pub(in crate::ui) fn handle_popover_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(kind) = self.overlays.popover else {
            return false;
        };
        let mut entries = self.popover_entries(kind, window);
        let len = entries.len();
        if len == 0 {
            return false;
        }
        match key {
            "up" | "down" => {
                let delta = if key == "down" { 1 } else { -1 };
                self.overlays.popover_index =
                    ListCursor::move_by(self.overlays.popover_index, delta, len);
                if let Some(ix) = self.overlays.popover_index
                    && let Some(child_ix) = entries.get(ix).and_then(|e| e.scroll_child)
                {
                    self.overlays.menu_scroll.scroll_to_item(child_ix);
                }
                self.notify_ui(cx);
                true
            }
            "home" | "end" => {
                self.overlays.popover_index = ListCursor::edge(key == "end", len);
                if let Some(ix) = self.overlays.popover_index
                    && let Some(child_ix) = entries.get(ix).and_then(|e| e.scroll_child)
                {
                    self.overlays.menu_scroll.scroll_to_item(child_ix);
                }
                self.notify_ui(cx);
                true
            }
            "enter" => {
                let Some(idx) = ListCursor::clamp(self.overlays.popover_index, len) else {
                    return false;
                };
                let entry = entries.swap_remove(idx);
                self.execute_popover_action(entry.action, window, cx);
                true
            }
            _ => false,
        }
    }
}

fn render_value_popover(
    model: &Entity<WindowShell>,
    kind: PopoverKind,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = m.overlays.popover_index;
    let (values, title, hint, list_id, row_id) = if kind == PopoverKind::PhotoZoom {
        (
            build_photo_zoom_model(m),
            loc.pick("缩放比例", "Photo Zoom"),
            m.paired_key_hint("zoom_out", "zoom_in"),
            "photo-zoom-list",
            "photo-zoom-option",
        )
    } else {
        (
            build_speed_model(m),
            loc.pick("播放速度", "Playback Speed"),
            m.paired_key_hint("speed_down", "speed_up"),
            "speed-list",
            "speed-opt",
        )
    };
    let scroll_nodes = values.into_render_parts(focused_ix).scroll;
    let rows = scroll_nodes.into_iter().map(|node| match node {
        RenderScrollNode::Action(item) => {
            let action = item.action;
            select_row(
                (row_id, item.row.index),
                item.label,
                None,
                item.row.active,
                item.kb_focused,
                true,
                t,
                cx,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_popover_action(action.clone(), w, cx);
            }))
        }
        RenderScrollNode::Static(never) => match never {},
    });

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(title, hint, t, cx))
        .child(
            div()
                .id(list_id)
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .py(px(4.))
                .flex()
                .flex_col()
                .children(rows),
        )
}

fn render_playback_mode_popover(
    model: &Entity<WindowShell>,
    mode_model: PopoverModel<NeverStatic, PlaybackModeRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = m.overlays.popover_index;
    let mode_hint = m.key_hint("cycle_playback_mode");
    let scroll_nodes = mode_model.into_render_parts(focused_ix).scroll;
    let rows = scroll_nodes.into_iter().map(|node| match node {
        RenderScrollNode::Action(item) => {
            let action = item.action;
            let active = item.row.active;
            let glyph = playback_mode_icon(item.row.mode);
            with_kb_focus_ring(
                div()
                    .id(("playback-mode-opt", item.row.mode as usize))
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
                    .when(active, |d| d.bg(t.selected).text_color(t.text))
                    .when(!active, |d| {
                        d.text_color(t.text_muted)
                            .hover(|s| s.bg(t.hover).text_color(t.text))
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(
                                glyph,
                                IconSize::Sm,
                                if active { t.accent } else { t.text_dim },
                                t,
                            ))
                            .child(ellipsis_text(item.label).flex_1()),
                    )
                    .when(active, |d| {
                        d.child(icon(Icon::Check, IconSize::Sm, t.accent, t))
                    }),
                item.kb_focused,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_popover_action(action.clone(), w, cx);
            }))
        }
        RenderScrollNode::Static(never) => match never {},
    });

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("播放模式", "Playback Mode"),
            mode_hint,
            t,
            cx,
        ))
        .child(
            div()
                .id("playback-mode-list")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .py(px(4.))
                .flex()
                .flex_col()
                .children(rows),
        )
}

fn render_variants_popover(
    model: &Entity<WindowShell>,
    variants_model: PopoverModel<VariantStatic, VariantRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = m.overlays.popover_index;
    let scroll_nodes = variants_model.into_render_parts(focused_ix).scroll;
    let rows: Vec<AnyElement> = scroll_nodes
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Action(item) => {
                let action = item.action;
                select_row(
                    ("variant-opt", item.row.index),
                    item.label,
                    None,
                    item.row.active,
                    item.kb_focused,
                    true,
                    t,
                    cx,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.execute_popover_action(action.clone(), w, cx);
                }))
                .into_any_element()
            }
            RenderScrollNode::Static(VariantStatic::Empty) => div()
                .px(px(10.))
                .py(px(8.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(loc.pick(
                    "当前流没有可切换的清晰度档位",
                    "No switchable quality variants for this stream",
                ))
                .into_any_element(),
        })
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("清晰度与线路", "Quality & Stream"),
            None,
            t,
            cx,
        ))
        .child(
            div()
                .id("variants-list")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .max_h(px(240.))
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .py(px(4.))
                .flex()
                .flex_col()
                .children(rows),
        )
}

fn plugin_overflow_section_header(title: &'static str, t: ThemeTokens) -> AnyElement {
    div()
        .w_full()
        .px(px(10.))
        .pt(px(4.))
        .pb(px(2.))
        .text_size(t.text_xs)
        .text_color(t.text_faint)
        .child(title)
        .into_any_element()
}

fn render_plugin_overflow_popover(
    model: &Entity<WindowShell>,
    header_title: &'static str,
    overflow_model: PopoverModel<PluginOverflowStatic, PluginOverflowAction>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = m.overlays.popover_index;
    let scroll_nodes = overflow_model.into_render_parts(focused_ix).scroll;

    let children: Vec<AnyElement> = scroll_nodes
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Static(PluginOverflowStatic::Header(title)) => {
                plugin_overflow_section_header(title, t)
            }
            RenderScrollNode::Static(PluginOverflowStatic::Divider) => {
                menu_divider(t).into_any_element()
            }
            RenderScrollNode::Static(PluginOverflowStatic::Empty) => div()
                .px(px(8.))
                .py(px(8.))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(loc.pick("没有更多插件项", "No overflow plugin items"))
                .into_any_element(),
            RenderScrollNode::Static(PluginOverflowStatic::ReadOnlyStatus(row)) => {
                row.render(model, None, t, cx)
            }
            RenderScrollNode::Action(item) => {
                let action = item.action;
                match item.row {
                    PluginOverflowAction::Toolbar { plugin_id, button } => {
                        let active_accent = button.active || button.accent;
                        let custom_col = button
                            .color
                            .as_ref()
                            .map(|c| resolve_overlay_color(c, 1.0, t));
                        let text_col =
                            custom_col.unwrap_or(if active_accent { t.accent } else { t.text });
                        let icon_col =
                            custom_col.unwrap_or(if active_accent { t.accent } else { t.text_dim });
                        let icon_path = button
                            .icon
                            .as_deref()
                            .and_then(crate::assets::custom_icon_path)
                            .unwrap_or_else(|| crate::assets::icon_path(Icon::Puzzle));
                        let stable_id =
                            SharedString::from(format!("plugin-tb-ov:{plugin_id}:{}", button.id));
                        let row = div().id(stable_id);
                        #[cfg(any(debug_assertions, feature = "devtools"))]
                        let row = row.relative().child(super::chrome::plugin_button_probe(
                            &m.chrome.probes.toolbar_overflow_buttons,
                            &plugin_id,
                            &button.id,
                            &button.action_id,
                        ));
                        with_kb_focus_ring(
                            row.h(t.row_h)
                                .w_full()
                                .px(px(10.))
                                .flex()
                                .items_center()
                                .gap(px(8.))
                                .rounded(t.radius_sm)
                                .cursor_pointer()
                                .text_size(t.text_md)
                                .text_color(text_col)
                                .hover(|s| s.bg(t.hover))
                                .active(|s| s.bg(t.selected))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .when_some(
                                    button.tooltip.filter(|s| !s.is_empty()),
                                    |d, tip_str| d.tooltip(tip(tip_str, None)),
                                )
                                .child(plugin_icon_svg(icon_path, t.icon_sm, icon_col))
                                .child(ellipsis_text(item.label).flex_1()),
                            item.kb_focused,
                            t,
                        )
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            this.execute_popover_action(action.clone(), w, cx);
                        }))
                        .into_any_element()
                    }
                    PluginOverflowAction::Status(row) => {
                        row.render(model, Some((action, item.kb_focused)), t, cx)
                    }
                }
            }
        })
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(header_title, None, t, cx))
        .child(
            div()
                .id("plugin-overflow-list")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&m.overlays.menu_scroll)
                .p(px(4.))
                .flex()
                .flex_col()
                .children(children),
        )
}

#[cfg(test)]
mod tests {
    use iris_api::{StatusBadge, ToolbarButton};
    use iris_core::locale::UiLocale;

    use super::{
        FixedAction, PopoverAction, PopoverModel, RenderScrollNode, ScrollNode,
        build_plugin_overflow_model_from_items,
    };

    fn dummy_button(id: &str) -> (String, ToolbarButton) {
        (
            "demo.plugin".into(),
            ToolbarButton {
                id: id.into(),
                label: id.into(),
                icon: None,
                tooltip: None,
                action_id: format!("act:{id}"),
                active: false,
                accent: false,
                color: None,
            },
        )
    }

    fn dummy_badge(id: &str, actionable: bool) -> (String, StatusBadge) {
        (
            "demo.plugin".into(),
            StatusBadge {
                id: id.into(),
                text: id.into(),
                tooltip: None,
                accent: false,
                color: None,
                action_id: actionable.then(|| format!("st:{id}")),
            },
        )
    }

    #[test]
    fn popover_model_derives_consistent_entries_scroll_indices_and_focus_flags() {
        let model = PopoverModel {
            leading_fixed: vec![FixedAction {
                label: "toggle".into(),
                action: PopoverAction::ToggleSubtitles,
                row: "leading",
            }],
            scroll_nodes: vec![
                ScrollNode::Static("header"),
                ScrollNode::Action {
                    label: "track-1".into(),
                    action: PopoverAction::SelectSubtitle(1),
                    row: "t1",
                },
                ScrollNode::Static("divider"),
                ScrollNode::Action {
                    label: "track-2".into(),
                    action: PopoverAction::SelectSubtitle(2),
                    row: "t2",
                },
            ],
            trailing_fixed: vec![FixedAction {
                label: "load".into(),
                action: PopoverAction::LoadExternalSubtitle,
                row: "trailing",
            }],
        };

        let entries = model.entries();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].scroll_child, None);
        assert_eq!(entries[1].scroll_child, Some(1));
        assert_eq!(entries[2].scroll_child, Some(3));
        assert_eq!(entries[3].scroll_child, None);

        let parts = model.into_render_parts(Some(2));
        let (leading, scroll, trailing) = (parts.leading, parts.scroll, parts.trailing);
        assert!(!leading[0].kb_focused);
        assert!(matches!(scroll[0], RenderScrollNode::Static("header")));
        assert!(matches!(&scroll[1], RenderScrollNode::Action(a) if !a.kb_focused));
        assert!(matches!(scroll[2], RenderScrollNode::Static("divider")));
        assert!(matches!(&scroll[3], RenderScrollNode::Action(a) if a.kb_focused));
        assert!(!trailing[0].kb_focused);

        // Out-of-range focus (e.g. after dynamic track/item shrink) clamps to the last action row.
        let clamped_model = PopoverModel {
            leading_fixed: vec![FixedAction {
                label: "toggle".into(),
                action: PopoverAction::ToggleSubtitles,
                row: "leading",
            }],
            scroll_nodes: vec![ScrollNode::Static("header")],
            trailing_fixed: vec![FixedAction {
                label: "load".into(),
                action: PopoverAction::LoadExternalSubtitle,
                row: "trailing",
            }],
        };
        let clamped = clamped_model.into_render_parts(Some(99));
        assert!(!clamped.leading[0].kb_focused);
        assert!(clamped.trailing[0].kb_focused);
    }

    #[test]
    fn plugin_overflow_model_aligns_scroll_indices_with_direct_dom_children() {
        // Toolbar only: direct children 0..3.
        let (_, m) = build_plugin_overflow_model_from_items(
            vec![dummy_button("a"), dummy_button("b"), dummy_button("c")],
            Vec::new(),
            UiLocale::En,
        );
        let scroll_ix: Vec<Option<usize>> =
            m.entries().into_iter().map(|e| e.scroll_child).collect();
        assert_eq!(scroll_ix, vec![Some(0), Some(1), Some(2)]);

        // Statuses only (mixed clickable & read-only): children 0, 1, 2 -> actionable at 0 and 2.
        let (_, m) = build_plugin_overflow_model_from_items(
            Vec::new(),
            vec![
                dummy_badge("s0", true),
                dummy_badge("s1", false),
                dummy_badge("s2", true),
            ],
            UiLocale::En,
        );
        let scroll_ix: Vec<Option<usize>> =
            m.entries().into_iter().map(|e| e.scroll_child).collect();
        assert_eq!(scroll_ix, vec![Some(0), Some(2)]);

        // Both toolbar (2) and statuses (3):
        // 0: Toolbar header, 1..=2: toolbar rows, 3: divider, 4: Status header, 5..=7: status rows.
        let (_, m) = build_plugin_overflow_model_from_items(
            vec![dummy_button("t0"), dummy_button("t1")],
            vec![
                dummy_badge("s0", false),
                dummy_badge("s1", true),
                dummy_badge("s2", true),
            ],
            UiLocale::En,
        );
        let scroll_ix: Vec<Option<usize>> =
            m.entries().into_iter().map(|e| e.scroll_child).collect();
        assert_eq!(scroll_ix, vec![Some(1), Some(2), Some(6), Some(7)]);

        // Empty: static placeholder produces zero keyboard entries.
        let (_, m) = build_plugin_overflow_model_from_items(Vec::new(), Vec::new(), UiLocale::En);
        assert!(m.entries().is_empty());
        assert_eq!(m.scroll_nodes.len(), 1);
        assert_eq!(super::kb_bar_from_model(Some(0), &m), None);

        // Verify zero-alloc kb_bar_from_model across leading, scrolled (with statics), trailing & clamp.
        let model = PopoverModel {
            leading_fixed: vec![FixedAction {
                label: "Lead".into(),
                action: PopoverAction::ToggleSubtitles,
                row: (),
            }],
            scroll_nodes: vec![
                ScrollNode::Static(()),
                ScrollNode::Action {
                    label: "Mid0".into(),
                    action: PopoverAction::SelectSubtitle(1),
                    row: (),
                },
                ScrollNode::Static(()),
                ScrollNode::Action {
                    label: "Mid1".into(),
                    action: PopoverAction::SelectSubtitle(2),
                    row: (),
                },
            ],
            trailing_fixed: vec![FixedAction {
                label: "Trail".into(),
                action: PopoverAction::LoadExternalSubtitle,
                row: (),
            }],
        };
        assert_eq!(super::kb_bar_from_model(None, &model), None);
        assert_eq!(
            super::kb_bar_from_model(Some(0), &model),
            Some((0, 4, "Lead".into()))
        );
        assert_eq!(
            super::kb_bar_from_model(Some(1), &model),
            Some((1, 4, "Mid0".into()))
        );
        assert_eq!(
            super::kb_bar_from_model(Some(2), &model),
            Some((2, 4, "Mid1".into()))
        );
        assert_eq!(
            super::kb_bar_from_model(Some(3), &model),
            Some((3, 4, "Trail".into()))
        );
        assert_eq!(
            super::kb_bar_from_model(Some(99), &model),
            Some((3, 4, "Trail".into()))
        );
    }
}
