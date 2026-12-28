//! Playback control bar: responsive visibility shared with the More panel, the timeline row,
//! and the buttons every media kind ends with.

mod rows;

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_core::library::Kind;
use iris_core::player::format_time;

use super::super::WindowShell;
use super::super::kit::{Button, tip};
use super::super::state::PopoverKind;
use super::super::views::model_listener;
use super::timeline::render_timeline;
use super::{DOCK_PAD_X, anchor_wrap};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Plugin buttons beyond this count, and every plugin status, live in the plugin panel.
const MAX_TOOLBAR_BUTTONS: usize = 2;
// Largest label (88), icon (16), padding (14), inner & outer gaps (8), rounding.
const TOOLBAR_SLOT_W: f32 = 132.;

/// Controls that move into the More panel when the control bar is too narrow for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum DockOverflowControl {
    Subtitles,
    AudioTrack,
    Speed,
    Volume,
    PhotoZoom,
    PhotoRotateCw,
    PhotoFilmstrip,
}

/// Responsive visibility shared between the control bar and the More panel.
/// Widths are normalized to a 1.0x interface scale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct DockVisibility {
    pub(in crate::ui) show_frame_step: bool,
    pub(in crate::ui) show_idle_ab_loop: bool,
    pub(in crate::ui) show_ab_range: bool,
    pub(in crate::ui) show_subtitles: bool,
    pub(in crate::ui) show_audio_track: bool,
    pub(in crate::ui) show_speed: bool,
    pub(in crate::ui) show_volume_slider: bool,
    /// The slider is folded into the volume button and slides out under the pointer.
    pub(in crate::ui) volume_slider_on_hover: bool,
    /// Plugin buttons mounted on the control bar; the rest belong to the plugin panel.
    pub(in crate::ui) toolbar_inline: usize,
    pub(super) show_photo_labels: bool,
    pub(in crate::ui) show_photo_zoom: bool,
    pub(in crate::ui) show_photo_rotate: bool,
    pub(in crate::ui) show_photo_filmstrip: bool,
}

impl DockVisibility {
    pub(in crate::ui) fn for_width(
        avail_w: f32,
        ui_scale: f32,
        kind: Kind,
        toolbar_buttons: usize,
        precision_controls: bool,
        ab_active: bool,
    ) -> Self {
        let scale = if ui_scale.is_finite() && ui_scale > 0. {
            ui_scale
        } else {
            iris_core::settings::UiSize::Standard.layout_scale()
        };
        let w = if avail_w.is_finite() {
            avail_w.max(0.) / scale
        } else {
            0.
        };
        let photo = kind == Kind::Photo;
        let av = !photo;
        // Keep More and Fullscreen reachable even when a boosted slider slides out,
        // A–B timestamps grow to hours, and both plugin buttons use text labels.
        let show_ab_range = av && ab_active && w >= 680.;
        let show_idle_ab_loop =
            precision_controls && !ab_active && kind == Kind::Video && w >= 620.;
        let ab_width = if show_ab_range {
            176.
        } else if show_idle_ab_loop {
            56.
        } else {
            0.
        };
        let show_frame_step =
            precision_controls && kind == Kind::Video && w >= (ab_width + 604.0_f32).max(680.);
        let reserved = if photo {
            // Includes the filter, slideshow and animation actions. The counter can shrink.
            584.
        } else {
            492. + ab_width + if show_frame_step { 112. } else { 0. }
        };
        let slots = ((w - reserved).max(0.) / TOOLBAR_SLOT_W).floor() as usize;
        Self {
            show_frame_step,
            show_idle_ab_loop,
            show_ab_range,
            show_subtitles: kind == Kind::Video && w >= 460.,
            show_audio_track: av && w >= 540.,
            show_speed: av && w >= 600.,
            show_volume_slider: av && w >= 760.,
            volume_slider_on_hover: av && (600. ..760.).contains(&w),
            toolbar_inline: toolbar_buttons.min(MAX_TOOLBAR_BUTTONS).min(slots),
            show_photo_labels: photo && w >= 600.,
            show_photo_zoom: photo && w >= 340.,
            show_photo_rotate: photo && w >= 420.,
            show_photo_filmstrip: photo && w >= 320.,
        }
    }

    pub(in crate::ui) fn volume_inline(self) -> bool {
        self.show_volume_slider || self.volume_slider_on_hover
    }

    /// Controls the More panel lists first because the control bar has no room for them.
    pub(in crate::ui) fn overflow_controls(self, kind: Kind) -> Vec<DockOverflowControl> {
        use DockOverflowControl::*;
        let controls: &[(bool, DockOverflowControl)] = match kind {
            Kind::Video => &[
                (self.show_subtitles, Subtitles),
                (self.show_audio_track, AudioTrack),
                (self.show_speed, Speed),
                (self.volume_inline(), Volume),
            ],
            Kind::Audio => &[
                // Lyrics tracks are rare enough on audio that they never take a button.
                (false, Subtitles),
                (self.show_audio_track, AudioTrack),
                (self.show_speed, Speed),
                (self.volume_inline(), Volume),
            ],
            Kind::Photo => &[
                (self.show_photo_zoom, PhotoZoom),
                (self.show_photo_rotate, PhotoRotateCw),
                (self.show_photo_filmstrip, PhotoFilmstrip),
            ],
        };
        controls
            .iter()
            .filter(|(visible, _)| !visible)
            .map(|(_, control)| *control)
            .collect()
    }
}

/// Format-aware monospace minimum width (`MM:SS`, `H:MM:SS`, `HH:MM:SS`, optionally prefixed with `-`)
/// so toggling remaining time or crossing digit boundaries (`9:59 -> 10:00`) never jitters adjacent
/// buttons or timeline endpoints.
pub(super) fn timestamp_min_w(
    duration: f64,
    time_pos: f64,
    include_minus: bool,
    pad_x: f32,
    text_size: f32,
) -> f32 {
    let dur = if duration.is_finite() {
        duration.max(0.)
    } else {
        0.
    };
    let pos = if time_pos.is_finite() {
        time_pos.max(0.)
    } else {
        0.
    };
    let max_sec = dur.max(pos);
    let total_seconds = max_sec as u64;
    let hours = total_seconds / 3_600;
    let base_chars = if hours == 0 {
        5.0
    } else {
        // `format_time` keeps all hour digits, so 100:00:00 needs one more
        // reserved glyph than 10:00:00. Reserve the exact width up front.
        (hours.ilog10() + 7) as f32
    };
    let chars = base_chars + if include_minus { 1.0 } else { 0.0 };
    let font_px = if text_size.is_finite() && text_size > 0. {
        text_size
    } else {
        11.0
    };
    let pad = if pad_x.is_finite() { pad_x.max(0.) } else { 0. };
    (chars * font_px * 0.64 + pad * 2.0).ceil()
}

/// Elapsed time, the timeline and the total (or remaining) time.
pub(super) fn render_timeline_row(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let state = m.playback_view().state();
    let loc = m.ui_locale();
    let label_h = px((20. * t.ui_scale).round());
    let label = || {
        div()
            .flex_none()
            .h(label_h)
            .flex()
            .items_center()
            .whitespace_nowrap()
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
    };
    let row = div()
        .flex_none()
        .w_full()
        .h(px(super::timeline_row_height(t.ui_scale)))
        .px(px(DOCK_PAD_X))
        .flex()
        .items_end()
        .gap(px(12.));
    if state.is_live {
        return row
            .child(
                label()
                    .font_family(ThemeFonts::of(cx).ui)
                    .text_color(t.accent)
                    .child(loc.pick("直播", "Live")),
            )
            .child(render_timeline(model, t, cx))
            .into_any_element();
    }
    let known = state.duration.is_finite() && state.duration > 0.;
    let font_px = f32::from(t.text_sm);
    let left_min_w = timestamp_min_w(state.duration, state.time_pos, false, 0., font_px);
    row.child(
        label()
            .min_w(px(left_min_w))
            .text_color(t.text)
            .child(format_time(state.time_pos)),
    )
    .child(render_timeline(model, t, cx))
    .when(known, |row| {
        let remaining = m.chrome.show_remaining;
        let text = if remaining {
            format!(
                "\u{2212}{}",
                format_time((state.duration - state.time_pos).max(0.))
            )
        } else {
            format_time(state.duration)
        };
        let min_w = timestamp_min_w(state.duration, state.time_pos, remaining, 0., font_px);
        row.child(
            label()
                .id("timeline-total")
                .min_w(px(min_w))
                .justify_end()
                .cursor_pointer()
                .text_color(t.text_dim)
                .hover(|s| s.text_color(t.text))
                .tooltip(tip(
                    if remaining {
                        loc.pick("显示总时长", "Show Total Time")
                    } else {
                        loc.pick("显示剩余时间", "Show Remaining Time")
                    },
                    None,
                ))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.chrome.show_remaining = !this.chrome.show_remaining;
                    this.notify_ui(cx);
                }))
                .child(text),
        )
    })
    .into_any_element()
}

/// The control row for `kind`, ending with More and Fullscreen.
pub(super) fn render_dock_controls_row(
    model: &Entity<WindowShell>,
    kind: Kind,
    vis: DockVisibility,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    rows::build(model, kind, vis, ThemeTokens::of(cx), window, cx)
}

pub(super) fn render_more_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> AnyElement {
    let open = m.overlays.popover == Some(PopoverKind::More) || m.overlays.popover_view.from_more;
    let btn = Button::icon("more", Icon::More, t)
        .aria_label(m.ui_locale().pick("更多", "More"))
        .aria_expanded(open)
        .selected(open)
        .tooltip(tip(m.ui_locale().pick("更多", "More"), None))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::More, w, cx);
        }));
    anchor_wrap(m.chrome.probes.popover_slot(PopoverKind::More), btn).into_any_element()
}

pub(super) fn render_fullscreen_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let fs = m.is_fullscreen();
    Button::icon(
        ("fs-dock", usize::from(fs)),
        if fs {
            Icon::FullscreenExit
        } else {
            Icon::Fullscreen
        },
        t,
    )
    .stop_mouse_down(MouseButton::Left)
    .tooltip(tip(
        if fs {
            loc.pick("退出全屏", "Exit Fullscreen")
        } else {
            loc.pick("全屏", "Fullscreen")
        },
        m.key_hint("toggle_fullscreen"),
    ))
    .on_click(model_listener(model, |this, _, w, cx| {
        this.toggle_fullscreen(w, cx)
    }))
}

#[cfg(test)]
mod tests {
    use super::{DockOverflowControl::*, DockVisibility, timestamp_min_w};
    use iris_core::library::Kind;

    #[test]
    fn narrow_controls_have_a_single_home_at_each_breakpoint() {
        for scale in [1., 1.25, 1.5] {
            let layout = |width, kind| {
                DockVisibility::for_width(width * scale, scale, kind, 0, false, false)
            };
            let video = |width| layout(width, Kind::Video).overflow_controls(Kind::Video);
            assert_eq!(video(459.), [Subtitles, AudioTrack, Speed, Volume]);
            assert_eq!(video(460.), [AudioTrack, Speed, Volume]);
            assert_eq!(video(540.), [Speed, Volume]);
            assert!(video(600.).is_empty());
            assert!(layout(759., Kind::Video).volume_slider_on_hover);
            let wide = layout(760., Kind::Video);
            assert!(wide.show_volume_slider && !wide.volume_slider_on_hover);
            assert_eq!(
                layout(760., Kind::Audio).overflow_controls(Kind::Audio),
                [Subtitles]
            );
            let photos = |width| layout(width, Kind::Photo).overflow_controls(Kind::Photo);
            assert_eq!(photos(300.), [PhotoZoom, PhotoRotateCw, PhotoFilmstrip]);
            assert_eq!(photos(360.), [PhotoRotateCw]);
            assert!(photos(440.).is_empty());
        }
    }

    #[test]
    fn precision_and_plugin_controls_share_the_space_after_transport() {
        let video =
            |width, active| DockVisibility::for_width(width, 1., Kind::Video, 8, true, active);
        let active = video(700., true);
        assert!(active.show_ab_range && !active.show_frame_step && !active.show_idle_ab_loop);
        assert_eq!(active.toolbar_inline, 0);
        let idle = video(700., false);
        assert!(idle.show_frame_step && idle.show_idle_ab_loop);
        let wide = video(1200., true);
        assert!(wide.show_frame_step && wide.show_ab_range);
        assert_eq!(wide.toolbar_inline, 2);
        assert_eq!(video(f32::NAN, false).toolbar_inline, 0);
    }

    #[test]
    fn timestamp_min_w_scales_by_duration_format_minus_sign_and_font_size() {
        // MM:SS (5 chars) at 11px mono -> 36px; crossing 9:59 -> 10:00 stays constant.
        let short_a = timestamp_min_w(600., 599., false, 0., 11.);
        let short_b = timestamp_min_w(600., 600., false, 0., 11.);
        assert_eq!(short_a, 36.0);
        assert_eq!(short_a, short_b);

        // Remaining-time reservation adds one monospace glyph width (and symmetric padding).
        let short_minus = timestamp_min_w(600., 120., true, 2., 11.);
        assert!(short_minus > short_a);
        assert_eq!(short_minus, 47.0);

        // Hour-long media reserves H:MM:SS upfront even while elapsed is still 00:05.
        let hour_start = timestamp_min_w(7200., 5., false, 0., 11.);
        let hour_mid = timestamp_min_w(7200., 3605., false, 0., 11.);
        assert_eq!(hour_start, hour_mid);
        assert_eq!(hour_start, 50.0);

        // 10+ hour streams reserve HH:MM:SS cleanly, and non-finite inputs stay finite.
        assert!(timestamp_min_w(40_000., 0., false, 0., 11.) > hour_start);
        // Three-digit hours must reserve the full `100:00:00` width too.
        assert!(
            timestamp_min_w(360_000., 0., false, 0., 11.)
                > timestamp_min_w(40_000., 0., false, 0., 11.)
        );
        assert_eq!(
            timestamp_min_w(f64::NAN, f64::INFINITY, false, f32::NAN, f32::NAN),
            36.0
        );
    }
}
