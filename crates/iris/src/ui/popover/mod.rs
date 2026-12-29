//! Panels anchored to the control bar or title bar button that opened them.
//!
//! Every panel is one [`PopoverModel`]: the rows drawn, their order and the keyboard walk all
//! come from the same list, so they cannot drift apart.

mod actions;
mod menu;
mod menus;
mod more;
pub(in crate::ui) mod presets;
mod slideshow;
mod tracks;

use gpui::{
    App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled, Window, div,
    px,
};
use iris_core::catalog::SidebarMode;

pub(super) use actions::{PopoverAction, PopoverSelection};
use menu::{ICON_INDENT, INDENT, MenuNode, PopoverModel};

use super::WindowShell;
use super::kit::modal::menu_backdrop;
use super::plugin_ui::panels::PanelKey;
use super::state::PopoverKind;
use crate::theme::{FLOAT_GAP, SPACE_LG, SPACE_MD, SPACE_SM, ThemeTokens};

const POPOVER_ANCHOR_OFFSET: f32 = 6.;
const POPOVER_PAD_Y: f32 = 6.;
const POPOVER_MIN_W: f32 = 140.;
const POPOVER_MIN_H: f32 = 96.;
const POPOVER_MAX_H: f32 = 560.;
const POPOVER_SIDEBAR_CLEARANCE: f32 = 20.;

/// A line inside a panel that opens in place. Cleared whenever the panel changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PopoverSection {
    Quality,
    Chapters,
    SecondSubtitle,
    OutputDevice,
    MoreOptions,
}

/// What the open popover shows beyond its kind.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct PopoverView {
    pub(super) open_sections: Vec<PopoverSection>,
    /// Reached from "More", so the panel sits on that button and offers a way back.
    pub(super) from_more: bool,
}

impl PopoverView {
    pub(super) fn is_open(&self, section: PopoverSection) -> bool {
        self.open_sections.contains(&section)
    }

    pub(super) fn toggle(&mut self, section: PopoverSection) {
        if self.is_open(section) {
            self.open_sections.retain(|open| *open != section);
        } else {
            self.open_sections.push(section);
        }
    }
}

/// Only the playback mode button travels with a detached playlist.
/// None denotes the player window, including docked and floating panels.
fn detached_owner(kind: PopoverKind, playlist_detached: bool) -> Option<PanelKey> {
    (kind == PopoverKind::PlaybackMode && playlist_detached)
        .then_some(PanelKey::Native(SidebarMode::Playlist))
}

pub(super) fn for_window(m: &WindowShell, panel: Option<PanelKey>) -> Option<PopoverKind> {
    let kind = m.overlays.popover?;
    (detached_owner(kind, m.playlist_panel_detached()) == panel).then_some(kind)
}

/// The rows of whichever panel is open; drawing and key handling both start here.
fn build_model(m: &WindowShell, kind: PopoverKind, window: &Window, cx: &App) -> PopoverModel {
    let mut nodes = match kind {
        PopoverKind::Subtitles => tracks::subtitle_nodes(m),
        PopoverKind::Audio => tracks::audio_nodes(m),
        PopoverKind::Speed => menus::speed_nodes(m),
        PopoverKind::PhotoZoom => menus::photo_zoom_nodes(m),
        PopoverKind::PlaybackMode => menus::playback_mode_nodes(m),
        PopoverKind::Variants => menus::quality_nodes(m, 0.),
        PopoverKind::PluginOverflow => menus::plugin_nodes(m, window),
        PopoverKind::More => more::more_nodes(m, window, cx),
        PopoverKind::Presets => presets::preset_nodes(m),
    };
    if m.overlays.popover_view.from_more {
        nodes.insert(0, menus::back_row(m.ui_locale(), kind));
        nodes.insert(1, MenuNode::divider());
    }
    PopoverModel(nodes)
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

fn popover_width(kind: PopoverKind) -> f32 {
    match kind {
        PopoverKind::PlaybackMode => 220.,
        PopoverKind::PhotoZoom | PopoverKind::PluginOverflow | PopoverKind::Variants => 260.,
        PopoverKind::Subtitles
        | PopoverKind::Audio
        | PopoverKind::Speed
        | PopoverKind::More
        | PopoverKind::Presets => 300.,
    }
}

fn compute_popover_placement(
    m: &WindowShell,
    kind: PopoverKind,
    fullscreen: bool,
    t: ThemeTokens,
    window: &Window,
) -> PopoverPlacement {
    let pop_scale = t.ui_scale.max(1.0);
    let base_pop_w: f32 = (popover_width(kind) * pop_scale).round();
    let base_max_h: f32 = (POPOVER_MAX_H * pop_scale).round();

    let win_sz = window.viewport_size();
    let vw = f32::from(win_sz.width);
    let vh = f32::from(win_sz.height);
    let panels = m.panel_insets(vw, vh);
    let pop_w = base_pop_w.min((vw - SPACE_LG).max(POPOVER_MIN_W));

    let anchor = if m.overlays.popover_view.from_more {
        m.popover_anchor(PopoverKind::More)
    } else {
        m.popover_anchor(kind)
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
    let content = build_model(m, kind, window, cx).render(model, t, cx);

    let mut base = div()
        .id("popover")
        .occlude()
        .absolute()
        .w(px(placement.pop_w))
        .max_h(px(placement.max_h))
        .overflow_hidden()
        .flex()
        .flex_col()
        .py(px(POPOVER_PAD_Y))
        .rounded(t.radius_lg)
        .bg(t.panel)
        .border_1()
        .border_color(t.line_strong)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(content);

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
    use iris_core::settings::UiSize;

    use super::{
        POPOVER_MIN_W, PanelKey, PopoverSection, PopoverView, SidebarMode, clamp_popover_left,
        detached_owner, popover_width,
    };
    use crate::theme::{SPACE_LG, SPACE_SM, ThemeTokens};
    use crate::ui::state::PopoverKind;

    #[test]
    fn playback_mode_follows_the_playlist_while_player_menus_stay_put() {
        let mode = PopoverKind::PlaybackMode;
        assert_eq!(detached_owner(mode, false), None);
        assert_eq!(
            detached_owner(mode, true),
            Some(PanelKey::Native(SidebarMode::Playlist))
        );
        for kind in [PopoverKind::Speed, PopoverKind::More, PopoverKind::Presets] {
            assert_eq!(detached_owner(kind, true), None);
        }
    }

    #[test]
    fn panels_fit_the_smallest_window_at_every_interface_size() {
        for size in UiSize::ALL {
            let t = ThemeTokens::resolve_scaled("graphite", None, size);
            for kind in [
                PopoverKind::More,
                PopoverKind::Speed,
                PopoverKind::PhotoZoom,
            ] {
                let wanted = (popover_width(kind) * t.ui_scale.max(1.0)).round();
                let vw = iris_app::MIN_WINDOW_SIZE.0;
                let width = wanted.min((vw - SPACE_LG).max(POPOVER_MIN_W));
                let left = clamp_popover_left(vw, width, vw * 0.8, Some((0., vw)));
                assert!(left >= SPACE_SM && left + width <= vw - SPACE_SM);
            }
        }
    }

    #[test]
    fn sections_open_and_close_independently() {
        let mut view = PopoverView::default();
        view.toggle(PopoverSection::Chapters);
        view.toggle(PopoverSection::MoreOptions);
        view.toggle(PopoverSection::Chapters);
        assert!(!view.is_open(PopoverSection::Chapters));
        assert!(view.is_open(PopoverSection::MoreOptions));
    }
}
