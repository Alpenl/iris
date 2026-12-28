//! Floating menus anchored directly to their trigger buttons (`t.radius_lg`),
//! plus playback mode, playback speed, stream quality variant, workspace presets, and plugin toolbar overflow popovers.
//!
//! All popovers derive both rendered rows and keyboard navigation entries (including
//! direct DOM `scroll_child` indices) from the same [`PopoverModel`] sequence so visual order,
//! labels, actions, and scroll targets cannot drift.

mod actions;
mod menus;
mod more;
pub(in crate::ui) mod presets;
mod tracks;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};

pub(super) use actions::{PopoverAction, PopoverSelection};

use super::WindowShell;
use super::kit::list_row::with_kb_focus_ring;
use super::kit::modal::menu_backdrop;
use super::kit::{ellipsis_text, tip};
use super::nav::ListCursor;
use super::plugin_ui::overlay::resolve_overlay_color;
use super::state::PopoverKind;
use super::views::model_listener;
use crate::theme::{FLOAT_GAP, SPACE_LG, SPACE_MD, SPACE_SM, ThemeFonts, ThemeTokens};

pub(super) const POPOVER_ROW_PAD_X: f32 = 10.;
const POPOVER_HEADER_PAD_Y: f32 = 3.;
const POPOVER_HEADER_MIN_H: f32 = 28.;
const POPOVER_HEADER_EXTRA_H: f32 = 6.;
const POPOVER_KB_BAR_PAD_Y: f32 = 5.;
const STATUS_DOT_SIZE: f32 = 6.;
const POPOVER_ANCHOR_OFFSET: f32 = 6.;
const POPOVER_MIN_W: f32 = 140.;
const POPOVER_MIN_H: f32 = 96.;
const POPOVER_SIDEBAR_CLEARANCE: f32 = 20.;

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

#[derive(Clone)]
pub(super) struct RenderAction<A> {
    pub(super) label: SharedString,
    pub(super) action: PopoverAction,
    pub(super) kb_focused: bool,
    pub(super) row: A,
}

#[derive(Clone)]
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

    fn rows(&self) -> impl Iterator<Item = (&SharedString, &PopoverAction, Option<usize>)> {
        fn fixed<A>(item: &FixedAction<A>) -> (&SharedString, &PopoverAction, Option<usize>) {
            (&item.label, &item.action, None)
        }
        self.leading_fixed
            .iter()
            .map(fixed)
            .chain(
                self.scroll_nodes
                    .iter()
                    .enumerate()
                    .filter_map(|(ix, node)| match node {
                        ScrollNode::Action { label, action, .. } => Some((label, action, Some(ix))),
                        ScrollNode::Static(_) => None,
                    }),
            )
            .chain(self.trailing_fixed.iter().map(fixed))
    }

    fn owned_entry(
        (label, action, scroll_child): (&SharedString, &PopoverAction, Option<usize>),
    ) -> PopoverEntry {
        PopoverEntry {
            label: label.clone(),
            action: action.clone(),
            scroll_child,
        }
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> Vec<PopoverEntry> {
        self.rows().map(Self::owned_entry).collect()
    }

    fn focused_index(&self, m: &WindowShell) -> Option<usize> {
        self.selected_index(m.live_popover_selection()?)
    }

    fn selected_index(&self, selected: &PopoverSelection) -> Option<usize> {
        self.rows()
            .position(|(label, action, _)| selected.matches(label, action))
    }

    pub(super) fn entry_count(&self) -> usize {
        self.rows().count()
    }

    pub(super) fn entry_label_at(&self, index: usize) -> Option<&SharedString> {
        self.rows().nth(index).map(|(label, ..)| label)
    }

    pub(super) fn into_render_parts(self, focused_ix: Option<usize>) -> PopoverRenderParts<S, A> {
        let focused_ix = ListCursor::clamp(focused_ix, self.entry_count());
        let mut next_ix = 0;
        let mut render = |label, action, row| {
            let kb_focused = focused_ix == Some(next_ix);
            next_ix += 1;
            RenderAction {
                label,
                action,
                kb_focused,
                row,
            }
        };
        PopoverRenderParts {
            leading: self
                .leading_fixed
                .into_iter()
                .map(|item| render(item.label, item.action, item.row))
                .collect(),
            scroll: self
                .scroll_nodes
                .into_iter()
                .map(|node| match node {
                    ScrollNode::Static(row) => RenderScrollNode::Static(row),
                    ScrollNode::Action { label, action, row } => {
                        RenderScrollNode::Action(render(label, action, row))
                    }
                })
                .collect(),
            trailing: self
                .trailing_fixed
                .into_iter()
                .map(|item| render(item.label, item.action, item.row))
                .collect(),
        }
    }
}

/// Both More (the whole slot is hidden) and +N (some badges fit) use the
/// same keyboard action and visual row, including non-interactive badges.
#[derive(Clone)]
pub(super) struct PluginStatusRow<Id = String, Badge = iris_api::StatusBadge> {
    pub(super) plugin_id: Id,
    pub(super) badge: Badge,
}

// The virtualized More menu owns its rows. The +N menu only borrows them for this render.
impl<Id: AsRef<str>, Badge: std::borrow::Borrow<iris_api::StatusBadge>> PluginStatusRow<Id, Badge> {
    pub(super) fn into_node<S, A>(
        self,
        read_only: impl FnOnce(Self) -> S,
        clickable: impl FnOnce(Self) -> A,
    ) -> ScrollNode<S, A> {
        let badge = self.badge.borrow();
        if let Some(action_id) = badge.action_id.as_deref() {
            ScrollNode::Action {
                label: SharedString::from(&badge.text),
                action: PopoverAction::PluginControl {
                    plugin_id: self.plugin_id.as_ref().into(),
                    control: actions::PluginControlId::Status((&badge.id).into()),
                    action_id: action_id.into(),
                },
                row: clickable(self),
            }
        } else {
            ScrollNode::Static(read_only(self))
        }
    }

    pub(super) fn render(
        self,
        model: &Entity<WindowShell>,
        action: Option<(PopoverAction, bool)>,
        t: ThemeTokens,
        cx: &App,
    ) -> AnyElement {
        let loc = model.read(cx).ui_locale();
        let pid = self.plugin_id.as_ref();
        let badge = self.badge.borrow();
        let custom_col = badge
            .color
            .as_ref()
            .map(|c| resolve_overlay_color(c, 1.0, t));
        let dot_col = custom_col.unwrap_or(if badge.accent { t.accent } else { t.text_faint });
        let text_col = custom_col.unwrap_or(if badge.accent { t.text } else { t.text_muted });
        let tip_str = badge
            .tooltip
            .as_deref()
            .map(SharedString::from)
            .unwrap_or_else(|| {
                format!(
                    "{} · {} ({pid})",
                    loc.pick("插件状态", "Plugin Status"),
                    badge.text
                )
                .into()
            });
        let stable_id = SharedString::from(format!("plugin-st-ov:{pid}:{}", badge.id));
        let row = div()
            .id(stable_id)
            .h(t.row_h)
            .w_full()
            .px(px(POPOVER_ROW_PAD_X))
            .flex()
            .items_center()
            .gap(px(SPACE_SM))
            .rounded(t.radius_sm)
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .text_color(text_col)
            .tooltip(tip(tip_str, None))
            .child(div().flex_none().size(px(STATUS_DOT_SIZE)).bg(dot_col))
            .child(ellipsis_text(&badge.text).flex_1());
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

pub(super) fn popover_header(
    title: &'static str,
    hint: Option<SharedString>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .w_full()
        .min_h(px(
            (f32::from(t.control_h_sm) + POPOVER_HEADER_EXTRA_H).max(POPOVER_HEADER_MIN_H)
        ))
        .flex_none()
        .px(px(POPOVER_ROW_PAD_X))
        .py(px(POPOVER_HEADER_PAD_Y))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(SPACE_SM))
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

pub(super) fn kb_bar_from_model<S, A>(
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
        let min_l = span_l + SPACE_SM;
        let max_l = span_r - pop_w - SPACE_SM;
        if max_l >= min_l {
            return (anchor_cx - pop_w * 0.5).clamp(min_l, max_l);
        }
    }
    let max_l = (vw - pop_w - SPACE_SM).max(SPACE_SM);
    (anchor_cx - pop_w * 0.5).clamp(SPACE_SM, max_l)
}

struct PopoverPlacement {
    pop_w: f32,
    max_h: f32,
    margin_v: f32,
    left_px: Option<f32>,
    is_top_anchored: bool,
    vw: f32,
    right_inset: f32,
}

fn popover_base_size(kind: PopoverKind) -> (f32, f32) {
    let width = match kind {
        PopoverKind::PhotoZoom => 172.,
        PopoverKind::Variants => 204.,
        PopoverKind::PlaybackMode => 216.,
        PopoverKind::Speed => 220.,
        PopoverKind::PluginOverflow => 236.,
        PopoverKind::More => 276.,
        PopoverKind::Presets => 286.,
        PopoverKind::Subtitles | PopoverKind::Audio => 284.,
    };
    let max_h = match kind {
        PopoverKind::More | PopoverKind::Audio | PopoverKind::Presets | PopoverKind::Speed => 440.,
        PopoverKind::Subtitles => 440.,
        PopoverKind::PluginOverflow => 320.,
        _ => 360.,
    };
    (width, max_h)
}

fn compute_popover_placement(
    m: &WindowShell,
    kind: PopoverKind,
    fullscreen: bool,
    t: ThemeTokens,
    window: &Window,
) -> PopoverPlacement {
    let pop_scale = t.ui_scale.max(1.0);
    let (raw_w, raw_h) = popover_base_size(kind);
    let base_pop_w: f32 = (raw_w * pop_scale).round();
    let base_max_h: f32 = (raw_h * pop_scale).round();

    let win_sz = window.viewport_size();
    let vw = f32::from(win_sz.width);
    let vh = f32::from(win_sz.height);
    let panels = m.panel_insets(vw, vh);
    let pop_w = base_pop_w.min((vw - SPACE_LG).max(POPOVER_MIN_W));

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
    let player_span = (!is_top_anchored && panels.left + panels.right > 0.)
        .then_some((panels.left, vw - panels.right));
    let left_px = anchor.map(|ab| {
        if kind == PopoverKind::Presets {
            let right = f32::from(ab.origin.x) + f32::from(ab.size.width);
            (right - pop_w).clamp(SPACE_SM, (vw - pop_w - SPACE_SM).max(SPACE_SM))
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
                    f32::from(t.titlebar_h) + POPOVER_ANCHOR_OFFSET
                }
            },
            |ab| {
                (f32::from(ab.origin.y) + f32::from(ab.size.height) + POPOVER_ANCHOR_OFFSET)
                    .max(SPACE_SM)
            },
        );
        (
            top,
            base_max_h.min((vh - top - SPACE_SM).max(POPOVER_MIN_H)),
        )
    } else {
        let pres = m.shell_presentation();
        let floating_offset = if pres.has_media {
            pres.floating_dock.margin_bottom
        } else {
            0.
        };
        let bottom = anchor.map_or_else(
            || m.effective_dock_height(t).max(f32::from(t.dock_h)) + floating_offset + SPACE_SM,
            |ab| (vh - f32::from(ab.origin.y) + POPOVER_ANCHOR_OFFSET).max(SPACE_SM),
        );
        (
            bottom,
            base_max_h.min((vh - bottom - SPACE_SM).max(POPOVER_MIN_H)),
        )
    };

    PopoverPlacement {
        pop_w,
        max_h,
        margin_v,
        left_px,
        is_top_anchored,
        vw,
        right_inset: panels.right,
    }
}

fn render_popover_content(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    kind: PopoverKind,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> (AnyElement, Option<(usize, usize, SharedString)>) {
    match kind {
        PopoverKind::Subtitles => {
            let sub_model = tracks::build_sub_model(m);
            let kb = kb_bar_from_model(sub_model.focused_index(m), &sub_model);
            (
                tracks::render_sub_popover(model, sub_model, t, cx).into_any_element(),
                kb,
            )
        }
        PopoverKind::Audio => {
            let audio_model = tracks::build_audio_model(m);
            let kb = kb_bar_from_model(audio_model.focused_index(m), &audio_model);
            (
                tracks::render_audio_popover(model, audio_model, t, cx).into_any_element(),
                kb,
            )
        }
        PopoverKind::Speed => {
            let speed_model = menus::build_speed_model(m);
            (
                menus::render_speed_popover(model, speed_model, t, cx).into_any_element(),
                None,
            )
        }
        PopoverKind::PhotoZoom => (
            menus::render_value_popover(model, t, cx).into_any_element(),
            None,
        ),
        PopoverKind::PlaybackMode => {
            let mode_model = menus::build_playback_mode_model(m);
            (
                menus::render_playback_mode_popover(model, mode_model, t, cx).into_any_element(),
                None,
            )
        }
        PopoverKind::More => {
            let (is_visual, more_model) = more::build_more_model(m, window);
            let kb = more::keyboard_bar(m, &more_model);
            (
                more::render_more_popover(model, is_visual, more_model, t, cx).into_any_element(),
                kb,
            )
        }
        PopoverKind::Variants => {
            let variants_model = menus::build_variants_model(m);
            (
                menus::render_variants_popover(model, variants_model, t, cx).into_any_element(),
                None,
            )
        }
        PopoverKind::PluginOverflow => {
            let (header_title, overflow_model) = menus::build_plugin_overflow_model(m, window);
            (
                menus::render_plugin_overflow_popover(model, header_title, overflow_model, t, cx)
                    .into_any_element(),
                None,
            )
        }
        PopoverKind::Presets => {
            let presets_model = presets::build_presets_model(m);
            let kb = kb_bar_from_model(presets_model.focused_index(m), &presets_model);
            (
                presets::render_presets_popover(model, presets_model, t, cx).into_any_element(),
                kb,
            )
        }
    }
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
    let placement = compute_popover_placement(m, kind, fullscreen, t, window);
    let (content, kb_bar) = render_popover_content(model, m, kind, t, window, cx);

    let mut base = div()
        .id("popover")
        .occlude()
        .absolute()
        .w(px(placement.pop_w))
        .max_h(px(placement.max_h))
        .overflow_hidden()
        .flex()
        .flex_col()
        .rounded(t.radius_lg)
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(content)
        .when_some(kb_bar, |d, (ix, total, label)| {
            d.child(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(POPOVER_ROW_PAD_X))
                    .py(px(POPOVER_KB_BAR_PAD_Y))
                    .bg(t.hover)
                    .border_t_1()
                    .border_color(t.accent)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(SPACE_SM))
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

    let panel = if placement.is_top_anchored {
        base = base.top(px(placement.margin_v));
        if let Some(left) = placement.left_px {
            base.left(px(left))
        } else {
            base.right(px(if fullscreen { FLOAT_GAP } else { SPACE_MD }))
        }
    } else {
        base = base.bottom(px(placement.margin_v));
        if let Some(left) = placement.left_px {
            base.left(px(left))
        } else {
            let fallback_right = if placement.vw - placement.right_inset
                >= placement.pop_w + POPOVER_SIDEBAR_CLEARANCE
            {
                placement.right_inset + SPACE_MD
            } else {
                SPACE_MD
            };
            base.right(px(fallback_right))
        }
    };

    menu_backdrop("popover-backdrop", model, |this, window, cx| {
        this.dismiss_popover(cx);
        this.reconcile_input_focus(window, cx);
        this.reconcile_dock_hover(window, cx);
        this.notify_ui(cx);
    })
    .child(panel)
}

#[cfg(test)]
mod tests {
    use iris_core::player::{SPEED_STEPS, SubtitleSlot};
    use iris_core::settings::UiSize;

    use super::{
        FixedAction, POPOVER_MIN_W, PopoverAction, PopoverModel, RenderScrollNode, ScrollNode,
        clamp_popover_left, popover_base_size,
    };
    use crate::theme::{SPACE_LG, SPACE_SM, ThemeTokens};
    use crate::ui::state::PopoverKind;

    #[test]
    fn speed_popover_size_scales_cleanly_across_all_ui_sizes_and_keeps_photo_zoom_untouched() {
        assert_eq!(popover_base_size(PopoverKind::PhotoZoom), (172., 360.));
        let (speed_w, speed_h) = popover_base_size(PopoverKind::Speed);
        assert_eq!((speed_w, speed_h), (220., 440.));

        for size in UiSize::ALL {
            let t = ThemeTokens::resolve_scaled("graphite", None, size);
            let scale = t.ui_scale.max(1.0);
            let scaled_w = (speed_w * scale).round();
            let scaled_h = (speed_h * scale).round();

            // Must comfortably fit header + all 11 speed rows + hold-speed-boost footer.
            let header_h = (f32::from(t.control_h_sm) + 6.).max(28.);
            let list_h = SPEED_STEPS.len() as f32 * f32::from(t.row_h) + 8.;
            let hold_footer_h = f32::from(t.control_h_sm) * 2. + 24.;
            assert!(
                scaled_h >= header_h + list_h + hold_footer_h,
                "Speed popover height {scaled_h} too small for {size:?}"
            );

            // Narrow window clamping preserves readability and stays within player span.
            let narrow_vw = iris_app::MIN_WINDOW_SIZE.0;
            let clamped_w = scaled_w.min((narrow_vw - SPACE_LG).max(POPOVER_MIN_W));
            assert!(clamped_w <= narrow_vw - SPACE_LG);
            assert!(clamped_w >= POPOVER_MIN_W);
            let left =
                clamp_popover_left(narrow_vw, clamped_w, narrow_vw * 0.8, Some((0., narrow_vw)));
            assert!(left >= SPACE_SM && left + clamped_w <= narrow_vw - SPACE_SM);
        }
    }

    #[test]
    fn popover_model_derives_consistent_entries_scroll_indices_and_focus_flags() {
        let model = PopoverModel {
            leading_fixed: vec![FixedAction {
                label: "toggle".into(),
                action: PopoverAction::SelectSubtitle(9),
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
                action: PopoverAction::LoadExternalSubtitle(SubtitleSlot::Primary),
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
                action: PopoverAction::SelectSubtitle(9),
                row: "leading",
            }],
            scroll_nodes: vec![ScrollNode::Static("header")],
            trailing_fixed: vec![FixedAction {
                label: "load".into(),
                action: PopoverAction::LoadExternalSubtitle(SubtitleSlot::Primary),
                row: "trailing",
            }],
        };
        let clamped = clamped_model.into_render_parts(Some(99));
        assert!(!clamped.leading[0].kb_focused);
        assert!(clamped.trailing[0].kb_focused);
    }
}
