//! Calm host playback dock (`render_dock`): hidden on empty state, typed media transport
//! bound cleanly to [`DockStyle`] (`Standard`, `Floating`), plus volume bar.

mod dock;
mod fields;
mod timeline;

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, Rgba, ScrollEvent, StatefulInteractiveElement, Styled, Window, canvas,
    div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::settings::DEFAULT_MAX_VOLUME;

pub(in crate::ui) use dock::{DockOverflowControl, DockSlotOccupancy, DockVisibility};
#[cfg(test)]
pub(in crate::ui) use dock::{DockToken, collapse_dock_tokens};
pub(in crate::ui) use fields::playback_mode_icon;

use super::WindowShell;
use super::actions::ToggleMute;
use super::kit::{Button, separator, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(in crate::ui) const FLOATING_DOCK_MAX_W: f32 = 760.;

const VOLUME_BAR_COUNT: usize = 10;
const VOLUME_BOOST_NORMAL_BARS: usize = 7;
const VOLUME_BOOST_SPLIT_RATIO: f64 = VOLUME_BOOST_NORMAL_BARS as f64 / VOLUME_BAR_COUNT as f64;
const BOOST_ZONE_UNLIT_ALPHA: f32 = 0.32;

/// Maps a normalized `[0.0, 1.0]` pointer position across the 10-bar dock volume slider to a
/// rounded playback volume percentage.
///
/// When `max_vol <= 100.0` (boost off), maps linearly `0..=100%`. When boost is enabled
/// (`max_vol > 100.0`, e.g. `200%`), maps piecewise so bars `1..=7` (`0.0..=0.7`) preserve
/// fine `0..=100%` precision and bars `8..=10` (`0.7..=1.0`) span `100..=max_vol`.
pub(in crate::ui) fn volume_from_bar_ratio(ratio: f64, max_vol: f64) -> f64 {
    let upper = max_vol.max(DEFAULT_MAX_VOLUME);
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let vol = if upper <= DEFAULT_MAX_VOLUME {
        r * DEFAULT_MAX_VOLUME
    } else if r <= VOLUME_BOOST_SPLIT_RATIO {
        (r / VOLUME_BOOST_SPLIT_RATIO) * DEFAULT_MAX_VOLUME
    } else {
        let boost_t = (r - VOLUME_BOOST_SPLIT_RATIO) / (1.0 - VOLUME_BOOST_SPLIT_RATIO);
        DEFAULT_MAX_VOLUME + boost_t * (upper - DEFAULT_MAX_VOLUME)
    };
    vol.round().clamp(0.0, upper)
}

/// Inverse of [`volume_from_bar_ratio`]: maps a playback volume percentage into `[0.0, 1.0]`.
pub(in crate::ui) fn volume_to_bar_ratio(volume: f64, max_vol: f64) -> f64 {
    let upper = max_vol.max(DEFAULT_MAX_VOLUME);
    let v = if volume.is_finite() {
        volume.clamp(0.0, upper)
    } else {
        0.0
    };
    if upper <= DEFAULT_MAX_VOLUME {
        v / DEFAULT_MAX_VOLUME
    } else if v <= DEFAULT_MAX_VOLUME {
        (v / DEFAULT_MAX_VOLUME) * VOLUME_BOOST_SPLIT_RATIO
    } else {
        let boost_t = (v - DEFAULT_MAX_VOLUME) / (upper - DEFAULT_MAX_VOLUME);
        VOLUME_BOOST_SPLIT_RATIO + boost_t * (1.0 - VOLUME_BOOST_SPLIT_RATIO)
    }
}

/// Number of lit bars (`0..=10`) for the dock volume slider.
pub(in crate::ui) fn volume_filled_bars(volume: f64, muted: bool, max_vol: f64) -> usize {
    if muted || !volume.is_finite() || volume <= 0.5 {
        return 0;
    }
    let ratio = volume_to_bar_ratio(volume, max_vol);
    ((ratio * VOLUME_BAR_COUNT as f64) - 1e-9)
        .ceil()
        .clamp(0.0, VOLUME_BAR_COUNT as f64) as usize
}

/// Returns `true` for bars `8..=10` (0-based indices `7..10`) when volume boost is enabled.
pub(in crate::ui) fn is_boost_zone_bar(bar_index: usize, max_vol: f64) -> bool {
    max_vol > DEFAULT_MAX_VOLUME && bar_index >= VOLUME_BOOST_NORMAL_BARS
}

pub(super) fn anchor_wrap(slot: Rc<Cell<Option<Bounds<Pixels>>>>, child: impl IntoElement) -> Div {
    div().relative().flex_none().child(child).child(
        canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {})
            .absolute()
            .inset_0()
            .size_full(),
    )
}

/// Platform-symmetric horizontal outer padding shared by Row 0 timeline and Row 1 controls
/// so left/right edges align vertically to the pixel across macOS and Windows.
pub(super) const fn dock_row_pad_x(compact: bool) -> f32 {
    if compact { 8. } else { 10. }
}

// The container and its non-shrinking ruler must reserve the same height.
fn floating_timeline_height(scale: f32) -> f32 {
    (20. * scale).round().max(20.)
}

pub(super) fn dock_sep(compact: bool, hide_dividers: bool, t: ThemeTokens) -> Div {
    if hide_dividers {
        let (h, mx) = if compact { (14., 3.) } else { (16., 6.) };
        div().flex_none().w(px(1.)).h(px(h)).mx(px(mx))
    } else if compact {
        div().flex_none().w(px(1.)).h(px(14.)).mx(px(3.)).bg(t.line)
    } else {
        separator(t)
    }
}

impl WindowShell {
    pub(in crate::ui) fn act_tip(
        &self,
        label: impl Into<gpui::SharedString>,
        action_id: &str,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        tip(label, self.key_hint(action_id))
    }

    pub(in crate::ui) fn paired_key_hint(
        &self,
        first_action: &str,
        second_action: &str,
    ) -> Option<gpui::SharedString> {
        match (self.key_hint(first_action), self.key_hint(second_action)) {
            (Some(a), Some(b)) => Some(format!("{a} / {b}").into()),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    pub(in crate::ui) fn effective_dock_height(&self, t: ThemeTokens) -> f32 {
        let base = f32::from(t.dock_h);
        let timeline_visible =
            self.settings().timeline_visibility != iris_core::settings::TimelineVisibility::Never;
        match self.playback_view().kind() {
            Some(Kind::Video | Kind::Audio) if timeline_visible => {
                base + floating_timeline_height(t.ui_scale)
            }
            Some(Kind::Photo) => base,
            None => 0.,
            _ => base,
        }
    }

    pub(in crate::ui) fn dock_available_width(&self, window: &Window) -> f32 {
        self.dock_width_for(f32::from(window.viewport_size().width))
    }

    pub(in crate::ui) fn dock_slot_occupancy(&self) -> DockSlotOccupancy {
        let has_stream_variant = self.plugins().active_stream_meta().is_some_and(|meta| {
            !meta.variants.is_empty()
                && self.playback_view().current_media_uri().is_some()
                && meta
                    .plugin_id
                    .as_deref()
                    .is_none_or(|pid| self.plugins().is_ready(pid))
        });
        DockSlotOccupancy {
            toolbar_buttons: self.visible_toolbar_buttons().len(),
            status_badges: self.visible_status_badges().len(),
            has_stream_variant,
        }
    }

    pub(in crate::ui) fn dock_visibility_for_kind(
        &self,
        kind: Kind,
        window: &Window,
    ) -> DockVisibility {
        let avail_w = self.dock_available_width(window);
        DockVisibility::for_scaled_width_with_precision(
            avail_w,
            self.settings().ui_size.layout_scale(),
            kind,
            self.effective_shell_config().dock_style,
            self.dock_slot_occupancy(),
            self.settings().dock_precision_controls,
        )
    }

    pub(in crate::ui) fn current_dock_visibility(&self, window: &Window) -> Option<DockVisibility> {
        let kind = self.playback_view().kind()?;
        Some(self.dock_visibility_for_kind(kind, window))
    }
}

pub(in crate::ui) fn render_dock(
    model: &Entity<WindowShell>,
    kind: Kind,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let vis = m.dock_visibility_for_kind(kind, window);
    let pres = m.shell_presentation();
    let has_timeline = matches!(kind, Kind::Video | Kind::Audio)
        && m.settings().timeline_visibility != iris_core::settings::TimelineVisibility::Never;
    let capsule = pres.floating_dock.capsule;
    let total_h = m.effective_dock_height(t);
    let pad_x = dock_row_pad_x(vis.compact);
    let gap_x = if vis.compact { 2. } else { 4. };
    let hide_dividers = pres.hide_dividers;
    let dock_slot = m.chrome.probes.dock_bounds.clone();

    let controls_children =
        dock::render_dock_controls_row(model, kind, vis, hide_dividers, window, cx);
    let controls_row = div()
        .id("dock-row-controls")
        .w_full()
        .flex_1()
        .min_h(t.control_h_md)
        .px(px(pad_x))
        .overflow_hidden()
        .flex()
        .items_center()
        .gap(px(gap_x))
        .children(controls_children);

    let top_timeline_row =
        has_timeline.then(|| dock::render_floating_timeline_row(model, vis.compact, t, cx));
    let flow_docked = pres.dock == super::chrome::DockState::Docked;
    let dock_bg = if flow_docked || t.dock_bg.a < 0.99 {
        t.dock_bg
    } else {
        t.overlay
    };

    div()
        .relative()
        .w_full()
        .h(px(total_h.max(f32::from(t.dock_h))))
        .flex_none()
        .flex()
        .flex_col()
        .justify_center()
        .bg(dock_bg)
        .when(capsule, |d| d.rounded(t.radius_lg))
        .when(!hide_dividers, |d| {
            let d = d.border_color(t.line_strong);
            if capsule {
                d.border_1()
            } else {
                d.border_t_1()
            }
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            canvas(move |b, _, _| dock_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0()
                .size_full(),
        )
        .children(top_timeline_row)
        .child(controls_row)
}

pub(super) fn render_volume(
    model: &Entity<WindowShell>,
    narrow: bool,
    compact: bool,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let volume = state.volume;
    let max_vol = m.settings().max_volume();
    let muted = state.muted;
    let silent = muted || volume <= 0.5;
    let boosted = !muted && volume > DEFAULT_MAX_VOLUME + 0.5;
    let filled = volume_filled_bars(volume, muted, max_vol);
    let boost_unlit = Rgba {
        a: BOOST_ZONE_UNLIT_ALPHA,
        ..t.accent
    };
    let vol_slot = m.chrome.probes.vol_bounds.clone();
    let mute_hint = m.key_hint("toggle_mute");
    let vol_hint = m.paired_key_hint("volume_down", "volume_up");
    let mono_font = ThemeFonts::of(cx).mono;
    div()
        .id("volume")
        .group("volume")
        .flex_none()
        .h(t.control_h_md)
        .flex()
        .items_center()
        .gap(px(if compact { 2. } else { 4. }))
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, |this, _, _, cx| {
                this.reset_volume(cx);
                cx.stop_propagation();
            }),
        )
        .on_scroll(model_listener(model, |this, ev: &ScrollEvent, _, cx| {
            let delta = this
                .chrome
                .scrub
                .wheel_delta(ev, crate::ui::state::WheelTarget::Volume);
            if delta.abs() >= 0.5 {
                this.adjust_volume_by(delta, cx);
            }
            cx.stop_propagation();
        }))
        .child(
            Button::icon(
                ("mute", usize::from(silent)),
                if silent {
                    Icon::VolumeMute
                } else {
                    Icon::Volume
                },
                t,
            )
            .selected(silent)
            .tooltip(tip(
                if silent {
                    loc.pick("取消静音 · 右键恢复 100%", "Unmute · right-click for 100%")
                } else {
                    loc.pick("静音 · 右键恢复 100%", "Mute · right-click for 100%")
                },
                mute_hint,
            ))
            .on_click_and_right_down(
                model_listener(model, |this, _, w, cx| {
                    this.toggle_mute(&ToggleMute, w, cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    this.reset_volume(cx);
                    cx.stop_propagation();
                }),
            ),
        )
        .when(!narrow, |d| {
            d.child(
                div()
                    .id("vol-bars")
                    .relative()
                    .flex()
                    .items_center()
                    .h(t.control_h_md)
                    .cursor_pointer()
                    .tooltip(tip(
                        if max_vol <= DEFAULT_MAX_VOLUME {
                            loc.pick(
                                "音量 · 点击或拖动调节，右键恢复 100%（音频菜单可开启 200% 增益）",
                                "Volume · Click or drag, right-click for 100% (enable 200% boost in Audio menu)",
                            )
                        } else {
                            loc.pick(
                                "音量 · 点击或拖动调节，右键恢复 100%",
                                "Volume · Click or drag to adjust, right-click for 100%",
                            )
                        },
                        vol_hint.clone(),
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        model_listener(model, |this, ev: &MouseDownEvent, _, cx| {
                            this.chrome.scrub.dragging_volume = true;
                            this.reveal_dock(cx);
                            this.set_volume_from_x(ev.position.x, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        model_listener(model, |this, _, _, cx| {
                            this.reset_volume(cx);
                            cx.stop_propagation();
                        }),
                    )
                    .child(
                        canvas(move |b, _, _| vol_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                    .children((0..VOLUME_BAR_COUNT).map(|i| {
                        let on = i < filled;
                        let boost_bar = is_boost_zone_bar(i, max_vol);
                        div()
                            .w(px(if compact { 5. } else { 6. }))
                            .h(t.control_h_md)
                            .flex()
                            .items_center()
                            .child(
                                div()
                                    .w(px(if compact { 3. } else { 4. }))
                                    .h(px(10.))
                                    .rounded(px(1.))
                                    .when(on && boost_bar, |d| d.bg(t.accent))
                                    .when(on && !boost_bar, |d| {
                                        d.bg(t.text_dim)
                                            .group_hover("volume", move |s| s.bg(t.text))
                                    })
                                    .when(!on && boost_bar, |d| d.bg(boost_unlit))
                                    .when(!on && !boost_bar, |d| d.bg(t.line_strong)),
                            )
                    })),
            )
            .when(!compact, |d| {
                let readout_min_w = (f32::from(t.text_sm) * 2.1 + 3.).ceil().max(26.);
                d.child(
                    div()
                        .id("vol-readout")
                        .flex_none()
                        .h(t.control_h_md)
                        .min_w(px(readout_min_w))
                        .pl(px(3.))
                        .flex()
                        .items_center()
                        .justify_end()
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .font_family(mono_font)
                        .text_size(t.text_sm)
                        .text_color(if muted {
                            t.text_faint
                        } else if boosted {
                            t.accent
                        } else {
                            t.text_dim
                        })
                        .tooltip(tip(
                            loc.pick("音量 · 右键恢复 100%", "Volume · right-click for 100%"),
                            vol_hint,
                        ))
                        .on_mouse_down(
                            MouseButton::Right,
                            model_listener(model, |this, _, _, cx| {
                                this.reset_volume(cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(if muted {
                            "0".to_string()
                        } else {
                            format!("{volume:.0}")
                        }),
                )
            })
        })
}

#[cfg(test)]
mod tests {
    use iris_core::settings::{BOOST_MAX_VOLUME, DEFAULT_MAX_VOLUME};

    use super::{
        VOLUME_BAR_COUNT, VOLUME_BOOST_NORMAL_BARS, dock_row_pad_x, is_boost_zone_bar,
        volume_filled_bars, volume_from_bar_ratio, volume_to_bar_ratio,
    };

    #[test]
    fn floating_timeline_reserves_its_scaled_height_above_the_controls() {
        use iris_core::settings::UiSize;
        for (size, height) in [
            (UiSize::Small, 20.),
            (UiSize::Standard, 22.),
            (UiSize::Large, 25.),
            (UiSize::XLarge, 28.),
        ] {
            assert_eq!(super::floating_timeline_height(size.layout_scale()), height);
        }
    }

    #[test]
    fn timeline_and_controls_share_row_padding() {
        assert_eq!(dock_row_pad_x(true), 8.0);
        assert_eq!(dock_row_pad_x(false), 10.0);
    }

    #[test]
    fn volume_bar_linear_mode_roundtrips_0_to_100() {
        assert_eq!(volume_from_bar_ratio(0.0, DEFAULT_MAX_VOLUME), 0.0);
        assert_eq!(volume_from_bar_ratio(0.5, DEFAULT_MAX_VOLUME), 50.0);
        assert_eq!(volume_from_bar_ratio(0.7, DEFAULT_MAX_VOLUME), 70.0);
        assert_eq!(volume_from_bar_ratio(1.0, DEFAULT_MAX_VOLUME), 100.0);
        assert_eq!(volume_from_bar_ratio(f64::NAN, DEFAULT_MAX_VOLUME), 0.0);

        for vol in 0..=100 {
            let v = f64::from(vol);
            let ratio = volume_to_bar_ratio(v, DEFAULT_MAX_VOLUME);
            assert!((ratio - v / 100.0).abs() < 1e-12);
            assert_eq!(volume_from_bar_ratio(ratio, DEFAULT_MAX_VOLUME), v);
        }

        for bar in 0..VOLUME_BAR_COUNT {
            assert!(!is_boost_zone_bar(bar, DEFAULT_MAX_VOLUME));
            let center = (bar as f64 + 0.5) / VOLUME_BAR_COUNT as f64;
            let vol = volume_from_bar_ratio(center, DEFAULT_MAX_VOLUME);
            assert_eq!(volume_filled_bars(vol, false, DEFAULT_MAX_VOLUME), bar + 1);
        }
        assert_eq!(volume_filled_bars(100.0, true, DEFAULT_MAX_VOLUME), 0);
        assert_eq!(volume_filled_bars(0.0, false, DEFAULT_MAX_VOLUME), 0);
        assert_eq!(volume_filled_bars(100.0, false, DEFAULT_MAX_VOLUME), 10);
    }

    #[test]
    fn volume_bar_piecewise_boost_mode_preserves_lower_70_precision_and_maps_upper_30_to_200() {
        assert_eq!(BOOST_MAX_VOLUME, 200.0);
        assert_eq!(volume_from_bar_ratio(0.0, BOOST_MAX_VOLUME), 0.0);
        assert_eq!(volume_from_bar_ratio(0.35, BOOST_MAX_VOLUME), 50.0);
        assert_eq!(volume_from_bar_ratio(0.7, BOOST_MAX_VOLUME), 100.0);
        assert_eq!(volume_from_bar_ratio(0.85, BOOST_MAX_VOLUME), 150.0);
        assert_eq!(volume_from_bar_ratio(1.0, BOOST_MAX_VOLUME), 200.0);

        // Exact integer round-trip across the entire 0..=200% range.
        for vol in 0..=200 {
            let v = f64::from(vol);
            let ratio = volume_to_bar_ratio(v, BOOST_MAX_VOLUME);
            if vol <= 100 {
                assert!(
                    ratio <= 0.7 + 1e-12,
                    "vol {vol} exceeded lower 70%: {ratio}"
                );
            } else {
                assert!(
                    ratio > 0.7 && ratio <= 1.0 + 1e-12,
                    "vol {vol} outside upper 30%: {ratio}"
                );
            }
            assert_eq!(volume_from_bar_ratio(ratio, BOOST_MAX_VOLUME), v);
        }

        // Clicking the center of every bar 1..=10 lights exactly that bar count.
        for bar in 0..VOLUME_BAR_COUNT {
            assert_eq!(
                is_boost_zone_bar(bar, BOOST_MAX_VOLUME),
                bar >= VOLUME_BOOST_NORMAL_BARS
            );
            let center = (bar as f64 + 0.5) / VOLUME_BAR_COUNT as f64;
            let vol = volume_from_bar_ratio(center, BOOST_MAX_VOLUME);
            assert_eq!(volume_filled_bars(vol, false, BOOST_MAX_VOLUME), bar + 1);
        }

        // Boundary feedback: 100% fills bars 1..=7; >100% immediately lights bar 8; 200% fills 10.
        assert_eq!(volume_filled_bars(0.0, false, BOOST_MAX_VOLUME), 0);
        assert_eq!(volume_filled_bars(100.0, false, BOOST_MAX_VOLUME), 7);
        assert_eq!(volume_filled_bars(105.0, false, BOOST_MAX_VOLUME), 8);
        assert_eq!(volume_filled_bars(150.0, false, BOOST_MAX_VOLUME), 9);
        assert_eq!(volume_filled_bars(200.0, false, BOOST_MAX_VOLUME), 10);
        assert_eq!(volume_filled_bars(180.0, true, BOOST_MAX_VOLUME), 0);
    }
}
