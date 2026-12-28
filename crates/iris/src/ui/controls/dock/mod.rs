//! Typed responsive media transport dock layout (`DockVisibility::for_width`),
//! pure separator-collapsing builder (`collapse_dock_tokens`), and shared dock widgets.

mod rows;

use crate::ui::kit::IconSize;
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_core::library::Kind;
use iris_core::player::format_time;
use iris_core::settings::DockStyle;

use super::super::WindowShell;
use super::super::kit::{Button, icon, icon_on_ghost, tip};
use super::super::plugin_ui::{
    MAX_VISIBLE_STATUS_BADGES, visible_status_badge_limit, visible_toolbar_limit,
};
use super::super::state::PopoverKind;
use super::super::views::model_listener;
use super::timeline::render_timeline;
use super::{anchor_wrap, dock_row_pad_x, dock_sep};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Width reclamation starts from four occupied button slots. The inline limit
/// is calculated separately by the responsive toolbar and ranges from 2 to 12.
const TOOLBAR_BASELINE_BUTTONS: usize = 4;

/// Live occupancy of optional plugin/stream slots on the bottom dock so empty slots do not
/// reserve phantom width and starve core controls (`Volume`, `Speed`, `Audio`, `Loop`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct DockSlotOccupancy {
    pub(in crate::ui) toolbar_buttons: usize,
    pub(in crate::ui) status_badges: usize,
    pub(in crate::ui) has_stream_variant: bool,
}

impl DockSlotOccupancy {
    /// Conservative worst-case slot occupancy used by static baseline `for_width`.
    #[cfg(test)]
    pub(in crate::ui) const WORST_CASE: Self = Self {
        toolbar_buttons: TOOLBAR_BASELINE_BUTTONS,
        status_badges: MAX_VISIBLE_STATUS_BADGES,
        has_stream_variant: true,
    };

    /// Normalized logical width reclaimed when optional plugin/stream slots are empty or sparse.
    /// Zero hidden slack: every occupied toolbar button, status badge, or stream variant
    /// immediately reduces reclaimed width, and `Kind::Photo` never claims stream-variant credit.
    pub(in crate::ui) fn reclaimed_width_for_kind(self, kind: Kind) -> f32 {
        let free_tb = TOOLBAR_BASELINE_BUTTONS.saturating_sub(self.toolbar_buttons) as f32 * 24.0;
        let free_status =
            MAX_VISIBLE_STATUS_BADGES.saturating_sub(self.status_badges) as f32 * 32.0;
        let free_variant = if kind != Kind::Photo && !self.has_stream_variant {
            18.0
        } else {
            0.0
        };
        free_tb + free_status + free_variant
    }
}

/// Every secondary dock control that can overflow into `MoreMenu` when window width narrows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) enum DockOverflowControl {
    Subtitles,
    AudioTrack,
    Speed,
    StreamVariant,
    Loop,
    Volume,
    Favorite,
    MediaInfo,
    PluginToolbar,
    PluginStatus,
    PhotoZoom,
    PhotoFit,
    PhotoActualSize,
    PhotoRotateCw,
    PhotoFlipH,
    PhotoFilmstrip,
}

/// Deterministic responsive visibility matrix shared between `controls/dock` and `popover/more.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct DockVisibility {
    pub(in crate::ui) compact: bool,
    pub(in crate::ui) show_frame_step: bool,
    pub(in crate::ui) show_idle_ab_loop: bool,
    pub(in crate::ui) show_subtitles: bool,
    pub(in crate::ui) show_audio_track: bool,
    pub(in crate::ui) show_audio_lang: bool,
    pub(in crate::ui) show_speed: bool,
    pub(in crate::ui) show_loop: bool,
    pub(in crate::ui) show_volume_bars: bool,
    pub(in crate::ui) show_favorite: bool,
    pub(in crate::ui) show_info: bool,
    /// None routes the entire group to More. Otherwise the first N items are
    /// mounted on the dock and only the remaining items go to its +N menu.
    pub(in crate::ui) status_inline: Option<usize>,
    pub(in crate::ui) toolbar_inline: Option<usize>,
    pub(in crate::ui) show_stream_variant: bool,
    pub(in crate::ui) show_photo_zoom_pct: bool,
    pub(in crate::ui) show_photo_slideshow: bool,
    pub(in crate::ui) show_photo_fit: bool,
    pub(in crate::ui) show_photo_actual: bool,
    pub(in crate::ui) show_photo_rotate: bool,
    pub(in crate::ui) show_photo_flip_h: bool,
    pub(in crate::ui) show_photo_filmstrip: bool,
}

impl DockVisibility {
    #[cfg(test)]
    pub(in crate::ui) fn for_scaled_width(
        avail_w: f32,
        ui_scale: f32,
        kind: Kind,
        style: DockStyle,
    ) -> Self {
        Self::for_scaled_width_with_slots(
            avail_w,
            ui_scale,
            kind,
            style,
            DockSlotOccupancy::WORST_CASE,
        )
    }

    #[cfg(test)]
    pub(in crate::ui) fn for_scaled_width_with_slots(
        avail_w: f32,
        ui_scale: f32,
        kind: Kind,
        style: DockStyle,
        slots: DockSlotOccupancy,
    ) -> Self {
        Self::for_scaled_width_with_precision(avail_w, ui_scale, kind, style, slots, false)
    }

    pub(in crate::ui) fn for_scaled_width_with_precision(
        avail_w: f32,
        ui_scale: f32,
        kind: Kind,
        style: DockStyle,
        slots: DockSlotOccupancy,
        precision_controls: bool,
    ) -> Self {
        let scale = if ui_scale.is_finite() && ui_scale > 0. {
            ui_scale
        } else {
            iris_core::settings::UiSize::Standard.layout_scale()
        };
        let norm_w = if avail_w.is_finite() {
            avail_w.max(0.) / scale
        } else {
            0.
        };
        Self::for_width_with_precision(norm_w, kind, style, slots, precision_controls)
    }

    #[cfg(test)]
    pub(in crate::ui) fn for_width(avail_w: f32, kind: Kind, style: DockStyle) -> Self {
        Self::for_width_with_slots(avail_w, kind, style, DockSlotOccupancy::WORST_CASE)
    }

    #[cfg(test)]
    pub(in crate::ui) fn for_width_with_slots(
        avail_w: f32,
        kind: Kind,
        style: DockStyle,
        slots: DockSlotOccupancy,
    ) -> Self {
        Self::for_width_with_precision(avail_w, kind, style, slots, false)
    }

    pub(in crate::ui) fn for_width_with_precision(
        avail_w: f32,
        kind: Kind,
        style: DockStyle,
        slots: DockSlotOccupancy,
        precision_controls: bool,
    ) -> Self {
        let raw_w = if avail_w.is_finite() {
            avail_w.max(0.)
        } else {
            0.
        };
        let floating = style == DockStyle::Floating;
        // Reserve room for HH:MM:SS before reclaiming unused plugin and stream slots.
        let compact = raw_w < 680.;
        let available_w = if raw_w >= 460. {
            raw_w + slots.reclaimed_width_for_kind(kind)
        } else {
            raw_w
        };
        let (show_frame_step, show_idle_ab_loop, secondary_w) = match kind {
            Kind::Video => {
                let show = precision_controls && raw_w >= 620. && available_w >= 792.;
                let cost = if show { 112. } else { 0. };
                (show, show, (available_w - cost).max(0.))
            }
            Kind::Audio => {
                let show_ab = precision_controls && raw_w >= 560. && available_w >= 682.;
                let cost = if show_ab { 42. } else { 0. };
                (false, show_ab, (available_w - cost).max(0.))
            }
            Kind::Photo => (false, false, available_w),
        };

        // Gate plugin toolbar/status strictly on true geometric width (`raw_w`) so empty slots
        // never self-bootstrap plugin buttons onto a narrow dock and clip `More`/`Fullscreen`.
        let (status_min, toolbar_min) = match (kind, floating) {
            (Kind::Video, true) => (660., 540.),
            (Kind::Video, false) => (760., 620.),
            (Kind::Audio, true) => (640., 520.),
            (Kind::Audio, false) => (720., 580.),
            (Kind::Photo, true) => (660., 520.),
            (Kind::Photo, false) => (780., 560.),
        };
        // Precision video needs a wider dock for status badges in either dock style.
        let status_min = if show_frame_step { 880. } else { status_min };
        let status_inline = (raw_w >= status_min)
            .then(|| slots.status_badges.min(visible_status_badge_limit(raw_w)));
        let toolbar_inline =
            (raw_w >= toolbar_min).then(|| slots.toolbar_buttons.min(visible_toolbar_limit(raw_w)));

        // Secondary controls use the remaining width after frame-step and A-B controls.
        let (favorite_min, info_min) = match kind {
            Kind::Video => (760., 900.),
            Kind::Audio => (740., 880.),
            Kind::Photo => (720., 860.),
        };
        let photo = kind == Kind::Photo;
        Self {
            compact,
            show_frame_step,
            show_idle_ab_loop,
            status_inline,
            toolbar_inline,
            show_subtitles: !photo && secondary_w >= 520.,
            show_audio_track: !photo && secondary_w >= 560.,
            show_audio_lang: kind == Kind::Video && !floating && secondary_w >= 860.,
            show_speed: !photo && secondary_w >= 600.,
            show_loop: !photo && secondary_w >= 680.,
            show_volume_bars: !photo && secondary_w >= 640.,
            show_favorite: secondary_w >= favorite_min,
            show_info: secondary_w >= info_min,
            show_stream_variant: !photo && secondary_w >= 560.,
            show_photo_zoom_pct: photo && secondary_w >= 540.,
            show_photo_slideshow: photo && secondary_w >= 800.,
            show_photo_fit: photo && secondary_w >= 560.,
            show_photo_actual: photo && secondary_w >= 600.,
            show_photo_rotate: photo && secondary_w >= 640.,
            show_photo_flip_h: photo && secondary_w >= 760.,
            show_photo_filmstrip: photo && secondary_w >= 680.,
        }
    }

    /// Returns the exact list of secondary controls hidden on the dock at the current width so
    /// `MoreMenu` can surface them dynamically without losing mouse reachability.
    pub(in crate::ui) fn overflow_controls(self, kind: Kind) -> Vec<DockOverflowControl> {
        self.partition_secondary_controls(kind, false)
    }

    #[cfg(test)]
    pub(in crate::ui) fn visible_secondary_controls(self, kind: Kind) -> Vec<DockOverflowControl> {
        self.partition_secondary_controls(kind, true)
    }

    fn partition_secondary_controls(
        self,
        kind: Kind,
        want_visible: bool,
    ) -> Vec<DockOverflowControl> {
        use DockOverflowControl::*;

        let media: &[(bool, DockOverflowControl)] = match kind {
            Kind::Video | Kind::Audio => &[
                (self.show_subtitles, Subtitles),
                (self.show_audio_track, AudioTrack),
                (self.show_speed, Speed),
                (self.show_stream_variant, StreamVariant),
                (self.show_volume_bars, Volume),
                (self.show_loop, Loop),
            ],
            Kind::Photo => &[
                (self.show_photo_zoom_pct, PhotoZoom),
                (self.show_photo_fit, PhotoFit),
                (self.show_photo_actual, PhotoActualSize),
                (self.show_photo_rotate, PhotoRotateCw),
                (self.show_photo_flip_h, PhotoFlipH),
                (self.show_photo_filmstrip, PhotoFilmstrip),
            ],
        };
        let common = [
            (self.show_favorite, Favorite),
            (self.show_info, MediaInfo),
            (self.toolbar_inline.is_some(), PluginToolbar),
            (self.status_inline.is_some(), PluginStatus),
        ];
        media
            .iter()
            .chain(&common)
            .filter(|(visible, _)| *visible == want_visible)
            .map(|(_, ctrl)| *ctrl)
            .collect()
    }
}

/// Token in a horizontal dock row before separator collapsing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum DockToken<T> {
    Item(T),
    Separator,
    Spacer,
}

/// Pure separator-collapsing pass: strips leading, trailing, duplicate/adjacent, and
/// spacer-adjacent `Separator` tokens so bars never show dangling divider ticks.
pub(in crate::ui) fn collapse_dock_tokens<T>(tokens: Vec<DockToken<T>>) -> Vec<DockToken<T>> {
    let mut out: Vec<DockToken<T>> = Vec::with_capacity(tokens.len());
    let mut pending_sep = false;
    let mut has_item_since_break = false;

    for tok in tokens {
        match tok {
            DockToken::Separator => {
                if has_item_since_break {
                    pending_sep = true;
                }
            }
            DockToken::Spacer => {
                pending_sep = false;
                has_item_since_break = false;
                out.push(DockToken::Spacer);
            }
            DockToken::Item(item) => {
                if pending_sep {
                    out.push(DockToken::Separator);
                    pending_sep = false;
                }
                out.push(DockToken::Item(item));
                has_item_since_break = true;
            }
        }
    }
    out
}

fn materialize_tokens(
    tokens: Vec<DockToken<AnyElement>>,
    compact: bool,
    hide_dividers: bool,
    t: ThemeTokens,
) -> Vec<AnyElement> {
    collapse_dock_tokens(tokens)
        .into_iter()
        .map(|tok| match tok {
            DockToken::Item(el) => el,
            DockToken::Separator => dock_sep(compact, hide_dividers, t).into_any_element(),
            DockToken::Spacer => div().flex_1().min_w(px(4.)).into_any_element(),
        })
        .collect()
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

/// The curve fills the upper part of the row, so labels follow the track at its bottom.
fn align_to_track(row: gpui::Div, curve: bool) -> gpui::Div {
    if curve {
        row.items_end()
    } else {
        row.items_center()
    }
}

/// Renders row 0 for hover-overlay Video/Audio docks: elapsed + integrated timeline + total/remaining.
pub(super) fn render_floating_timeline_row(
    model: &Entity<WindowShell>,
    compact: bool,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let state = m.playback_view().state();
    let mono_font = ThemeFonts::of(cx).mono;
    let pad_x = dock_row_pad_x(compact);
    let curve = m.settings().timeline_curve;
    let row_h = super::floating_timeline_height(t.ui_scale, curve);
    if state.is_live {
        return div()
            .flex_none()
            .w_full()
            .h(px(row_h))
            .pt(px(2.))
            .px(px(pad_x))
            .flex()
            .map(|row| align_to_track(row, curve))
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono_font)
                    .text_size(t.text_sm)
                    .text_color(t.accent)
                    .child("● LIVE"),
            )
            .child(render_timeline(model, t, cx))
            .into_any_element();
    }
    let elapsed = format_time(state.time_pos);
    let right_text = if m.chrome.show_remaining && state.duration > 0. {
        format!(
            "-{}",
            format_time((state.duration - state.time_pos).max(0.))
        )
    } else if state.duration > 0. {
        format_time(state.duration)
    } else {
        "--:--".into()
    };
    let font_px = f32::from(t.text_sm);
    let left_min_w = timestamp_min_w(state.duration, state.time_pos, false, 0., font_px);
    let right_min_w = timestamp_min_w(state.duration, state.time_pos, true, 2., font_px);
    let loc = m.ui_locale();
    div()
        .flex_none()
        .w_full()
        .h(px(row_h))
        .pt(px(2.))
        .px(px(pad_x))
        .flex()
        .map(|row| align_to_track(row, curve))
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .min_w(px(left_min_w))
                .whitespace_nowrap()
                .font_family(mono_font.clone())
                .text_size(t.text_sm)
                .text_color(t.text)
                .child(elapsed),
        )
        .child(render_timeline(model, t, cx))
        .child(
            div()
                .id("float-time-right")
                .flex_none()
                .min_w(px(right_min_w))
                .flex()
                .items_center()
                .justify_end()
                .whitespace_nowrap()
                .px(px(2.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .font_family(mono_font)
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .tooltip(tip(
                    loc.pick("点击切换剩余 / 总时长", "Toggle Remaining / Total"),
                    None,
                ))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.chrome.show_remaining = !this.chrome.show_remaining;
                    this.notify_ui(cx);
                }))
                .child(right_text),
        )
        .into_any_element()
}

/// Renders the primary transport/controls row for `kind` at the active `DockVisibility`.
pub(super) fn render_dock_controls_row(
    model: &Entity<WindowShell>,
    kind: Kind,
    vis: DockVisibility,
    hide_dividers: bool,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let t = ThemeTokens::of(cx);
    let tokens = rows::build_tokens(model, kind, vis, t, window, cx);
    materialize_tokens(tokens, vis.compact, hide_dividers, t)
}

pub(super) fn render_favorite_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let loc = m.ui_locale();
    let uri = m.app.current_favorite_target()?;
    let favorite = m.catalog().store().is_favorite(&uri);
    Some(
        Button::ghost(("favorite", usize::from(favorite)), t)
            .child(if favorite {
                icon(Icon::StarFill, IconSize::Md, t.accent, t)
            } else {
                icon_on_ghost(Icon::Star, t.text_dim, t)
            })
            .tooltip(tip(
                if favorite {
                    loc.pick("取消收藏", "Remove Favorite")
                } else {
                    loc.pick("收藏", "Favorite")
                },
                m.key_hint("toggle_favorite"),
            ))
            .on_click(model_listener(model, move |this, _, _, cx| {
                if this.app.current_favorite_target().as_ref() == Some(&uri)
                    && this.catalog().store().is_favorite(&uri) == favorite
                {
                    this.toggle_favorite(cx);
                }
            })),
    )
}

pub(super) fn render_info_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> AnyElement {
    let open = m.overlays.info_open;
    Button::icon("info", Icon::Info, t)
        .selected(open)
        .tooltip(tip(m.info_label(), m.key_hint("toggle_info")))
        .on_click(model_listener(model, |this, _, _, cx| this.toggle_info(cx)))
}

pub(super) fn render_more_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    kind: Kind,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let more_pop = m.overlays.popover == Some(PopoverKind::More);
    let more_tip = match kind {
        Kind::Photo => loc.pick(
            "更多工具 / 幻灯片 / 色彩调整 / 镜像 / 详情",
            "More Tools / Slideshow / Image EQ / Flip / Info",
        ),
        Kind::Audio => loc.pick(
            "更多控制 / 跳转时间 / A-B 循环 / 标记 / 章节",
            "More Controls / Jump to Time / A-B Loop / Markers / Chapters",
        ),
        Kind::Video => loc.pick(
            "更多控制 / 画面比例 / 均衡器 / 旋转 / 截图 / 章节",
            "More Controls / Aspect / EQ / Rotate / Screenshot / Chapters",
        ),
    };
    let btn = Button::icon("more", Icon::More, t)
        .selected(more_pop)
        .tooltip(tip(more_tip, None))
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
            loc.pick("全屏播放", "Fullscreen Playback")
        },
        m.key_hint("toggle_fullscreen"),
    ))
    .on_click(model_listener(model, |this, _, w, cx| {
        this.toggle_fullscreen(w, cx)
    }))
}

#[cfg(test)]
mod tests {
    use super::timestamp_min_w;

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
