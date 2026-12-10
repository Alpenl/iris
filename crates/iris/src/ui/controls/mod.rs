//! Calm host playback dock (`render_dock`): hidden on empty state, typed media transport
//! bound cleanly to [`ResolvedChromeStyle`] (`Standard`, `DualRow`, `Floating`), plus volume bar.

mod dock;
mod fields;
mod timeline;

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    App, Bounds, Div, Entity, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    ParentElement, Pixels, ScrollWheelEvent, StatefulInteractiveElement, Styled, Window, canvas,
    div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::settings::ResolvedChromeStyle;

pub(in crate::ui) use dock::{DockOverflowControl, DockSlotOccupancy, DockVisibility};
#[cfg(test)]
pub(in crate::ui) use dock::{DockToken, collapse_dock_tokens};
#[cfg(test)]
pub(in crate::ui) use fields::visible_toolbar_count;
#[cfg(any(debug_assertions, feature = "devtools"))]
pub(in crate::ui) use fields::visible_toolbar_count_for_width;
pub(in crate::ui) use fields::{MAX_VISIBLE_TOOLBAR_BUTTONS, playback_mode_icon};

use super::WindowShell;
use super::actions::ToggleMute;
use super::kit::{icon_button, separator, tip};
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

pub(in crate::ui) const FLOATING_DOCK_MAX_W: f32 = 760.;

pub(super) fn anchor_wrap(
    slot: Rc<Cell<Option<Bounds<Pixels>>>>,
    child: impl IntoElement,
) -> impl IntoElement {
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

pub(super) fn dock_uses_floating_timeline(style: ResolvedChromeStyle, dock_floating: bool) -> bool {
    dock_floating
        || matches!(
            style,
            ResolvedChromeStyle::Floating | ResolvedChromeStyle::Minimal
        )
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

    /// Dock is hidden when no media is loaded (empty state) OR `DockMode::Hidden` is active.
    pub(in crate::ui) fn dock_is_visible(&self) -> bool {
        self.shell_presentation().dock_visible
    }

    /// Floating / bottom-hover dock overlay is active during fullscreen or `FloatingAutoHide` / `BottomHover`.
    pub(in crate::ui) fn floating_dock_active(&self) -> bool {
        self.shell_presentation().dock_floating
    }

    pub(in crate::ui) fn effective_dock_height(&self, t: ThemeTokens) -> f32 {
        let pres = self.shell_presentation();
        if !pres.dock_visible {
            return 0.;
        }
        let Some(kind) = self.playback_view().kind() else {
            return 0.;
        };
        let base = f32::from(t.dock_h);
        let has_timeline = matches!(kind, Kind::Video | Kind::Audio);
        if !has_timeline {
            return base;
        }
        let shell = self.effective_shell_config();
        let style = shell.chrome_style;
        if dock_uses_floating_timeline(style, pres.dock_floating) {
            base + 20.
        } else if shell.dock_is_dual_row() {
            base + 18.
        } else {
            base
        }
    }

    pub(in crate::ui) fn dock_available_width(&self, window: &Window) -> f32 {
        let pres = self.shell_presentation();
        let vw = f32::from(window.viewport_size().width);
        super::chrome::compute_dock_available_width(
            vw,
            self.is_fullscreen(),
            self.settings().directory_open,
            self.effective_sidebar_width_for(vw, self.is_fullscreen()),
            pres.dock_floating,
            pres.floating_dock,
        )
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
            has_dock_sidebar_toggle: self.windowed_titlebar_hidden(),
        }
    }

    pub(in crate::ui) fn dock_visibility_for_kind(
        &self,
        kind: Kind,
        window: &Window,
    ) -> DockVisibility {
        let avail_w = self.dock_available_width(window);
        DockVisibility::for_scaled_width_with_slots(
            avail_w,
            self.settings().ui_font_scale,
            kind,
            self.effective_shell_config().chrome_style,
            self.dock_slot_occupancy(),
        )
    }

    pub(in crate::ui) fn current_dock_visibility(&self, window: &Window) -> Option<DockVisibility> {
        let kind = self.playback_view().kind()?;
        Some(self.dock_visibility_for_kind(kind, window))
    }
}

pub(in crate::ui) fn render_dock(
    model: &Entity<WindowShell>,
    floating: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let kind = m.playback_view().kind().unwrap_or(Kind::Video);
    let shell = m.effective_shell_config();
    let style = shell.chrome_style;
    let vis = m.dock_visibility_for_kind(kind, window);
    let pres = m.shell_presentation();
    let has_timeline = matches!(kind, Kind::Video | Kind::Audio);
    let capsule = floating && pres.floating_dock.capsule;
    let use_floating_timeline = dock_uses_floating_timeline(style, floating);
    let show_seam_timeline =
        has_timeline && !use_floating_timeline && style == ResolvedChromeStyle::Standard;
    let total_h = m.effective_dock_height(t);
    let pad_x = dock_row_pad_x(vis.compact);
    let gap_x = if vis.compact { 2. } else { 4. };
    let hide_dividers = pres.hide_dividers;
    let dock_slot = m.chrome.probes.dock_bounds.clone();

    let controls_children =
        dock::render_dock_controls_row(model, kind, style, vis, hide_dividers, window, cx);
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

    let top_timeline_row = if !has_timeline {
        None
    } else if use_floating_timeline {
        Some(dock::render_floating_timeline_row(
            model,
            vis.compact,
            t,
            cx,
        ))
    } else if shell.dock_is_dual_row() {
        Some(
            div()
                .id("dock-row-timeline")
                .w_full()
                .h(px(18.))
                .px(px(pad_x))
                .flex()
                .items_center()
                .child(timeline::render_timeline_inline(model, false, t, cx))
                .into_any_element(),
        )
    } else {
        None
    };

    let seam_timeline = show_seam_timeline.then(|| timeline::render_timeline(model, false, t, cx));
    let floating_bg = if t.dock_bg.a < 0.99 {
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
        .when(capsule, |d| {
            d.rounded(t.radius_lg)
                .bg(floating_bg)
                .when(!hide_dividers, |d| d.border_1().border_color(t.line_strong))
        })
        .when(floating && !capsule, |d| {
            d.bg(floating_bg)
                .border_t_1()
                .border_color(if hide_dividers { t.line } else { t.line_strong })
        })
        .when(!floating, |d| {
            d.bg(t.dock_bg)
                .when(!show_seam_timeline && !hide_dividers, |d| {
                    d.border_t_1().border_color(t.line)
                })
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
        .children(seam_timeline)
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
    let boosted = !muted && volume > 100.5;
    let filled = if muted {
        0
    } else {
        ((volume / max_vol) * 10.).round().clamp(0., 10.) as usize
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
        .on_scroll_wheel(model_listener(
            model,
            |this, ev: &ScrollWheelEvent, _, cx| {
                let delta = this.damped_volume_delta(ev);
                if delta.abs() >= 0.5 {
                    this.adjust_volume_by(delta, cx);
                }
                cx.stop_propagation();
            },
        ))
        .child(
            icon_button(
                ("mute", usize::from(silent)),
                if silent {
                    Icon::VolumeMute
                } else {
                    Icon::Volume
                },
                silent,
                t,
            )
            .tooltip(tip(
                if silent {
                    loc.pick("取消静音", "Unmute")
                } else {
                    loc.pick("静音", "Mute")
                },
                mute_hint,
            ))
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_mute(&ToggleMute, w, cx);
            })),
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
                        loc.pick(
                            "音量 · 点击或按住拖动调节",
                            "Volume · Click or drag to adjust",
                        ),
                        vol_hint,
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
                    .child(
                        canvas(move |b, _, _| vol_slot.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .inset_0()
                            .size_full(),
                    )
                    .children((0..10).map(|i| {
                        let on = i < filled;
                        let bar_boosted = boosted && ((i + 1) as f64 / 10.) * max_vol > 100.5;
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
                                    .when(on && bar_boosted, |d| d.bg(t.accent))
                                    .when(on && !bar_boosted, |d| {
                                        d.bg(t.text_dim)
                                            .group_hover("volume", move |s| s.bg(t.text))
                                    })
                                    .when(!on, |d| d.bg(t.line_strong)),
                            )
                    })),
            )
            .when(!compact, |d| {
                let readout_min_w = (f32::from(t.text_sm) * 2.1 + 3.).ceil().max(26.);
                d.child(
                    div()
                        .flex_none()
                        .min_w(px(readout_min_w))
                        .pl(px(3.))
                        .flex()
                        .items_center()
                        .justify_end()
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
    use iris_core::settings::ResolvedChromeStyle;

    use super::{dock_row_pad_x, dock_uses_floating_timeline};

    #[test]
    fn hover_overlay_av_docks_unify_on_integrated_floating_timeline_and_symmetric_padding() {
        // Docked (non-floating) Standard and DualRow keep seam / flat inline timelines.
        assert!(!dock_uses_floating_timeline(
            ResolvedChromeStyle::Standard,
            false,
        ));
        assert!(!dock_uses_floating_timeline(
            ResolvedChromeStyle::DualRow,
            false,
        ));
        // All hover-overlay AV docks (Standard, DualRow, Floating, Minimal) enclose their
        // timeline inside the 2-row hover dock box so there is zero seam-overhang hazard.
        for style in [
            ResolvedChromeStyle::Standard,
            ResolvedChromeStyle::DualRow,
            ResolvedChromeStyle::Floating,
            ResolvedChromeStyle::Minimal,
        ] {
            assert!(
                dock_uses_floating_timeline(style, true),
                "expected integrated floating timeline for hover {style:?}"
            );
        }
        assert!(dock_uses_floating_timeline(
            ResolvedChromeStyle::Floating,
            false,
        ));
        assert!(dock_uses_floating_timeline(
            ResolvedChromeStyle::Minimal,
            false,
        ));
        assert_eq!(dock_row_pad_x(true), 8.0);
        assert_eq!(dock_row_pad_x(false), 10.0);
    }
}
