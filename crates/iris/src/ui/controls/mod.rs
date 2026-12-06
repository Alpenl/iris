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

pub(in crate::ui) use dock::{DockOverflowControl, DockVisibility};
#[cfg(test)]
pub(in crate::ui) use dock::{DockToken, collapse_dock_tokens};
pub(in crate::ui) use fields::MAX_VISIBLE_TOOLBAR_BUTTONS;
#[cfg(any(test, debug_assertions, feature = "devtools"))]
pub(in crate::ui) use fields::visible_toolbar_count;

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
            .size_full(),
    )
}

pub(super) fn dock_sep(compact: bool, t: ThemeTokens) -> Div {
    if compact {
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

    /// Dock is completely hidden when no media is loaded (empty state).
    pub(in crate::ui) fn dock_is_visible(&self) -> bool {
        self.playback_view().kind().is_some()
    }

    /// Floating dock overlay is active during fullscreen or `Floating` chrome style (when media exists).
    pub(in crate::ui) fn floating_dock_active(&self) -> bool {
        self.dock_is_visible()
            && (self.chrome.fullscreen
                || self.app.effective_chrome_style() == ResolvedChromeStyle::Floating)
    }

    /// Frameless hover-reveal titlebar is ONLY active in windowed `Floating` style while sidebar is
    /// collapsed and media is playing — when `dir_open == true`, the titlebar docks in normal flow
    /// so it never occludes sidebar tabs.
    pub(in crate::ui) fn frameless_titlebar_active(&self) -> bool {
        !self.chrome.fullscreen
            && self.app.effective_chrome_style() == ResolvedChromeStyle::Floating
            && !self.settings().directory_open
            && self.dock_is_visible()
    }

    pub(in crate::ui) fn effective_dock_height(&self, t: ThemeTokens) -> f32 {
        let Some(kind) = self.playback_view().kind() else {
            return 0.;
        };
        let base = f32::from(t.dock_h);
        let has_timeline = matches!(kind, Kind::Video | Kind::Audio);
        match self.app.effective_chrome_style() {
            ResolvedChromeStyle::Standard => base,
            ResolvedChromeStyle::DualRow => {
                if has_timeline {
                    base + 18.
                } else {
                    base
                }
            }
            ResolvedChromeStyle::Floating | ResolvedChromeStyle::Minimal => {
                if has_timeline {
                    base + 20.
                } else {
                    base
                }
            }
        }
    }

    pub(in crate::ui) fn dock_available_width(&self, window: &Window) -> f32 {
        let total = f32::from(window.viewport_size().width);
        let base = if !self.chrome.fullscreen && self.settings().directory_open {
            (total - self.settings().directory_width).max(0.)
        } else {
            total
        };
        if self.app.effective_chrome_style() == ResolvedChromeStyle::Floating {
            (base - 24.).clamp(0., FLOATING_DOCK_MAX_W)
        } else {
            base
        }
    }

    pub(in crate::ui) fn current_dock_visibility(&self, window: &Window) -> Option<DockVisibility> {
        let kind = self.playback_view().kind()?;
        let avail_w = self.dock_available_width(window);
        Some(DockVisibility::for_scaled_width(
            avail_w,
            self.settings().ui_font_scale,
            kind,
            self.app.effective_chrome_style(),
        ))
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
    let style = m.app.effective_chrome_style();
    let avail_w = m.dock_available_width(window);
    let vis = DockVisibility::for_scaled_width(avail_w, t.ui_scale, kind, style);
    let has_timeline = matches!(kind, Kind::Video | Kind::Audio);
    let show_seam_timeline = has_timeline && style == ResolvedChromeStyle::Standard;
    let total_h = m.effective_dock_height(t);
    let pad_x = if crate::platform::IS_MACOS {
        10.
    } else if vis.compact {
        6.
    } else {
        8.
    };
    let gap_x = if vis.compact { 2. } else { 4. };
    let capsule = floating && style == ResolvedChromeStyle::Floating;
    let dock_slot = m.chrome.probes.dock_bounds.clone();

    let controls_children = dock::render_dock_controls_row(model, kind, style, vis, window, cx);
    let controls_row = div()
        .id("dock-row-controls")
        .w_full()
        .flex_1()
        .min_h(t.control_h_md)
        .px(px(pad_x))
        .flex()
        .items_center()
        .gap(px(gap_x))
        .children(controls_children);

    let top_timeline_row = if !has_timeline {
        None
    } else if style == ResolvedChromeStyle::DualRow {
        Some(
            div()
                .id("dock-row-timeline")
                .w_full()
                .h(px(18.))
                .px(px(pad_x + 2.))
                .flex()
                .items_center()
                .child(timeline::render_timeline_inline(model, false, t, cx))
                .into_any_element(),
        )
    } else if style == ResolvedChromeStyle::Floating {
        Some(dock::render_floating_timeline_row(model, t, cx))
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
                .border_1()
                .border_color(t.line_strong)
        })
        .when(floating && !capsule, |d| {
            d.bg(floating_bg)
                .when(!show_seam_timeline, |d| d.border_t_1().border_color(t.line))
        })
        .when(!floating, |d| {
            d.bg(t.dock_bg)
                .when(!show_seam_timeline, |d| d.border_t_1().border_color(t.line))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            canvas(move |b, _, _| dock_slot.set(Some(b)), |_, _, _, _| {})
                .absolute()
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
                let readout_min_w = (f32::from(t.text_sm) * 2.5 + 4.).ceil().max(32.);
                d.child(
                    div()
                        .flex_none()
                        .min_w(px(readout_min_w))
                        .pl(px(3.))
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
