//! Typed responsive media transport dock layout (`DockVisibility::for_width`),
//! pure separator-collapsing builder (`collapse_dock_tokens`), and shared dock widgets.

mod rows;

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::player::format_time;
use iris_core::settings::{ResolvedChromeStyle, Side};

use super::super::WindowShell;
use super::super::actions::{ToggleFavorite, ToggleFullscreen, ToggleInfo};
use super::super::kit::{ghost, icon, icon_button, icon_on_ghost, tip};
use super::super::plugin_ui::MAX_VISIBLE_STATUS_BADGES;
use super::super::state::PopoverKind;
use super::super::views::model_listener;
use super::fields::MAX_VISIBLE_TOOLBAR_BUTTONS;
use super::timeline::render_timeline_inline;
use super::{anchor_wrap, dock_sep};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

/// Live occupancy of optional plugin/stream slots on the bottom dock so empty slots do not
/// reserve phantom width and starve core controls (`Volume`, `Speed`, `Audio`, `Loop`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui) struct DockSlotOccupancy {
    pub(in crate::ui) toolbar_buttons: usize,
    pub(in crate::ui) status_badges: usize,
    pub(in crate::ui) has_stream_variant: bool,
    pub(in crate::ui) has_dock_sidebar_toggle: bool,
}

impl DockSlotOccupancy {
    /// Conservative worst-case slot occupancy used by static baseline `for_width`.
    #[cfg(test)]
    pub(in crate::ui) const WORST_CASE: Self = Self {
        toolbar_buttons: MAX_VISIBLE_TOOLBAR_BUTTONS,
        status_badges: MAX_VISIBLE_STATUS_BADGES,
        has_stream_variant: true,
        has_dock_sidebar_toggle: false,
    };

    /// Normalized logical width reclaimed when optional plugin/stream slots are empty or sparse.
    /// Zero hidden slack: every occupied toolbar button, status badge, or stream variant
    /// immediately reduces reclaimed width, and `Kind::Photo` never claims stream-variant credit.
    pub(in crate::ui) fn reclaimed_width_for_kind(self, kind: Kind) -> f32 {
        let free_tb =
            MAX_VISIBLE_TOOLBAR_BUTTONS.saturating_sub(self.toolbar_buttons) as f32 * 16.0;
        let free_status =
            MAX_VISIBLE_STATUS_BADGES.saturating_sub(self.status_badges) as f32 * 12.0;
        let free_variant = if kind != Kind::Photo && !self.has_stream_variant {
            18.0
        } else {
            0.0
        };
        let reclaimed = free_tb + free_status + free_variant;
        let extra_sidebar = if self.has_dock_sidebar_toggle {
            28.0
        } else {
            0.0
        };
        (reclaimed - extra_sidebar).max(0.0)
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
    pub(in crate::ui) show_time_total: bool,
    pub(in crate::ui) show_dual_extras: bool,
    pub(in crate::ui) show_subtitles: bool,
    pub(in crate::ui) show_audio_track: bool,
    pub(in crate::ui) show_audio_lang: bool,
    pub(in crate::ui) show_speed: bool,
    pub(in crate::ui) show_loop: bool,
    pub(in crate::ui) show_volume_bars: bool,
    pub(in crate::ui) show_favorite: bool,
    pub(in crate::ui) show_info: bool,
    pub(in crate::ui) show_plugin_status: bool,
    pub(in crate::ui) show_plugin_toolbar: bool,
    pub(in crate::ui) show_stream_variant: bool,
    pub(in crate::ui) show_photo_zoom_pct: bool,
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
        style: ResolvedChromeStyle,
    ) -> Self {
        Self::for_scaled_width_with_slots(
            avail_w,
            ui_scale,
            kind,
            style,
            DockSlotOccupancy::WORST_CASE,
        )
    }

    pub(in crate::ui) fn for_scaled_width_with_slots(
        avail_w: f32,
        ui_scale: f32,
        kind: Kind,
        style: ResolvedChromeStyle,
        slots: DockSlotOccupancy,
    ) -> Self {
        let scale = if ui_scale.is_finite() {
            ui_scale.clamp(
                iris_core::settings::MIN_UI_FONT_SCALE,
                iris_core::settings::MAX_UI_FONT_SCALE,
            )
        } else {
            1.0
        };
        let norm_w = if avail_w.is_finite() {
            avail_w.max(0.) / scale
        } else {
            0.
        };
        Self::for_width_with_slots(norm_w, kind, style, slots)
    }

    #[cfg(test)]
    pub(in crate::ui) fn for_width(avail_w: f32, kind: Kind, style: ResolvedChromeStyle) -> Self {
        Self::for_width_with_slots(avail_w, kind, style, DockSlotOccupancy::WORST_CASE)
    }

    pub(in crate::ui) fn for_width_with_slots(
        avail_w: f32,
        kind: Kind,
        style: ResolvedChromeStyle,
        slots: DockSlotOccupancy,
    ) -> Self {
        let raw_w = if avail_w.is_finite() {
            avail_w.max(0.)
        } else {
            0.
        };
        let floating = style == ResolvedChromeStyle::Floating;
        let dual_row = style == ResolvedChromeStyle::DualRow;
        // Gate plugin toolbar/status strictly on true geometric width (`raw_w`) so empty slots
        // never self-bootstrap plugin buttons onto a narrow dock and clip `More`/`Fullscreen`.
        let (show_plugin_status, show_plugin_toolbar) = match kind {
            Kind::Video => (
                if floating {
                    raw_w >= 660.
                } else if dual_row {
                    raw_w >= 900.
                } else {
                    raw_w >= 760.
                },
                if floating {
                    raw_w >= 540.
                } else {
                    raw_w >= 620.
                },
            ),
            Kind::Audio => (
                if floating {
                    raw_w >= 640.
                } else {
                    raw_w >= 720.
                },
                if floating {
                    raw_w >= 520.
                } else {
                    raw_w >= 580.
                },
            ),
            Kind::Photo => (
                if floating {
                    raw_w >= 660.
                } else {
                    raw_w >= 780.
                },
                if floating {
                    raw_w >= 520.
                } else {
                    raw_w >= 560.
                },
            ),
        };
        // Keep compact spacing/readout tied to true geometric width so `HH:MM:SS` docks stay
        // unclipped across the non-compact transition, while reclaiming unused plugin/variant
        // slot budget (`w`) for secondary media controls.
        let compact = raw_w < 680. || floating;
        let w = if raw_w >= 460. {
            raw_w + slots.reclaimed_width_for_kind(kind)
        } else {
            raw_w
        };
        match kind {
            Kind::Video => Self {
                compact,
                show_time_total: w >= 540. || floating,
                show_dual_extras: dual_row && raw_w >= 780.,
                show_subtitles: w >= 520.,
                show_audio_track: w >= 560.,
                show_audio_lang: w >= if dual_row { 920. } else { 860. } && !floating,
                show_speed: w >= 600.,
                show_loop: w >= 680.,
                show_volume_bars: w >= 640.,
                show_favorite: w >= if dual_row { 840. } else { 760. },
                show_info: w >= if dual_row { 960. } else { 900. },
                show_plugin_status,
                show_plugin_toolbar,
                show_stream_variant: w >= 560.,
                show_photo_zoom_pct: false,
                show_photo_fit: false,
                show_photo_actual: false,
                show_photo_rotate: false,
                show_photo_flip_h: false,
                show_photo_filmstrip: false,
            },
            Kind::Audio => Self {
                compact,
                show_time_total: w >= 520. || floating,
                show_dual_extras: false,
                show_subtitles: false,
                show_audio_track: w >= 520.,
                show_audio_lang: false,
                show_speed: w >= 560.,
                show_loop: w >= 640.,
                show_volume_bars: w >= 600.,
                show_favorite: w >= 700.,
                show_info: w >= 840.,
                show_plugin_status,
                show_plugin_toolbar,
                show_stream_variant: w >= 540.,
                show_photo_zoom_pct: false,
                show_photo_fit: false,
                show_photo_actual: false,
                show_photo_rotate: false,
                show_photo_flip_h: false,
                show_photo_filmstrip: false,
            },
            Kind::Photo => Self {
                compact,
                show_time_total: false,
                show_dual_extras: false,
                show_subtitles: false,
                show_audio_track: false,
                show_audio_lang: false,
                show_speed: false,
                show_loop: false,
                show_volume_bars: false,
                show_favorite: w >= 720.,
                show_info: w >= 860.,
                show_plugin_status,
                show_plugin_toolbar,
                show_stream_variant: false,
                show_photo_zoom_pct: w >= 540.,
                show_photo_fit: w >= 560.,
                show_photo_actual: w >= 600.,
                show_photo_rotate: w >= 640.,
                show_photo_flip_h: w >= 760.,
                show_photo_filmstrip: w >= 680.,
            },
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
        let pairs: &[(bool, DockOverflowControl)] = match kind {
            Kind::Video => &[
                (self.show_subtitles, DockOverflowControl::Subtitles),
                (self.show_audio_track, DockOverflowControl::AudioTrack),
                (self.show_speed, DockOverflowControl::Speed),
                (self.show_stream_variant, DockOverflowControl::StreamVariant),
                (self.show_volume_bars, DockOverflowControl::Volume),
                (self.show_loop, DockOverflowControl::Loop),
                (self.show_favorite, DockOverflowControl::Favorite),
                (self.show_info, DockOverflowControl::MediaInfo),
                (self.show_plugin_toolbar, DockOverflowControl::PluginToolbar),
            ],
            Kind::Audio => &[
                (self.show_audio_track, DockOverflowControl::AudioTrack),
                (self.show_speed, DockOverflowControl::Speed),
                (self.show_stream_variant, DockOverflowControl::StreamVariant),
                (self.show_volume_bars, DockOverflowControl::Volume),
                (self.show_loop, DockOverflowControl::Loop),
                (self.show_favorite, DockOverflowControl::Favorite),
                (self.show_info, DockOverflowControl::MediaInfo),
                (self.show_plugin_toolbar, DockOverflowControl::PluginToolbar),
            ],
            Kind::Photo => &[
                (self.show_photo_fit, DockOverflowControl::PhotoFit),
                (self.show_photo_actual, DockOverflowControl::PhotoActualSize),
                (self.show_photo_rotate, DockOverflowControl::PhotoRotateCw),
                (self.show_photo_flip_h, DockOverflowControl::PhotoFlipH),
                (
                    self.show_photo_filmstrip,
                    DockOverflowControl::PhotoFilmstrip,
                ),
                (self.show_favorite, DockOverflowControl::Favorite),
                (self.show_info, DockOverflowControl::MediaInfo),
                (self.show_plugin_toolbar, DockOverflowControl::PluginToolbar),
            ],
        };
        pairs
            .iter()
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

/// Renders row 0 for `Floating` Video/Audio capsule: elapsed + Pill timeline + total/remaining.
pub(super) fn render_floating_timeline_row(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let m = model.read(cx);
    let state = m.playback_view().state();
    let mono_font = ThemeFonts::of(cx).mono;
    let row_h = (18. * t.ui_scale).round().max(18.);
    if state.is_live {
        return div()
            .w_full()
            .h(px(row_h))
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .font_family(mono_font)
                    .text_size(t.text_xs)
                    .text_color(t.accent)
                    .child("● LIVE"),
            )
            .child(render_timeline_inline(model, true, t, cx))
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
    let loc = m.ui_locale();
    div()
        .w_full()
        .h(px(row_h))
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_family(mono_font.clone())
                .text_size(t.text_xs)
                .text_color(t.text)
                .child(elapsed),
        )
        .child(render_timeline_inline(model, true, t, cx))
        .child(
            div()
                .id("float-time-right")
                .flex_none()
                .whitespace_nowrap()
                .px(px(2.))
                .rounded(t.radius_sm)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover).text_color(t.text))
                .font_family(mono_font)
                .text_size(t.text_xs)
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
    style: ResolvedChromeStyle,
    vis: DockVisibility,
    hide_dividers: bool,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let t = ThemeTokens::of(cx);
    let tokens = match kind {
        Kind::Video | Kind::Audio => rows::build_av_tokens(model, kind, style, vis, t, cx),
        Kind::Photo => rows::build_photo_tokens(model, vis, t, window, cx),
    };
    materialize_tokens(tokens, vis.compact, hide_dividers, t)
}

pub(super) fn render_time_readout(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    show_total: bool,
    compact: bool,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let mono_font = ThemeFonts::of(cx).mono;
    if state.is_live {
        return div()
            .id("time-live")
            .flex_none()
            .whitespace_nowrap()
            .px(px(6.))
            .font_family(mono_font)
            .text_size(t.text_sm)
            .text_color(t.accent)
            .child("● LIVE")
            .into_any_element();
    }
    let elapsed = format_time(state.time_pos);
    let total = if m.chrome.show_remaining && state.duration > 0. {
        format!(
            "-{}",
            format_time((state.duration - state.time_pos).max(0.))
        )
    } else if state.duration > 0. {
        format_time(state.duration)
    } else {
        "--:--".into()
    };
    div()
        .id("time-readout")
        .h(t.control_h_md)
        .px(px(if compact { 4. } else { 6. }))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded(t.radius_sm)
        .font_family(mono_font)
        .text_size(t.text_sm)
        .whitespace_nowrap()
        .when(show_total, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .tooltip(tip(
                    loc.pick("点击切换剩余 / 总时长", "Toggle Remaining / Total"),
                    None,
                ))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.chrome.show_remaining = !this.chrome.show_remaining;
                    this.notify_ui(cx);
                }))
        })
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_color(t.text)
                .child(elapsed),
        )
        .when(show_total, |d| {
            d.child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(t.text_faint)
                    .child("/"),
            )
            .child(
                div()
                    .flex_none()
                    .whitespace_nowrap()
                    .text_color(t.text_dim)
                    .child(total),
            )
        })
        .into_any_element()
}

pub(super) fn render_favorite_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> Option<AnyElement> {
    let loc = m.ui_locale();
    let uri = m.playback_view().current_media_uri()?;
    let favorite = m.catalog().store().is_favorite(&uri);
    Some(
        ghost(("favorite", usize::from(favorite)), false, t)
            .child(if favorite {
                icon(Icon::StarFill, 16., t.accent)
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
            .on_click(model_listener(model, |this, _, w, cx| {
                this.toggle_favorite(&ToggleFavorite, w, cx);
            }))
            .into_any_element(),
    )
}

pub(super) fn render_info_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let open = m.overlays.info_open;
    icon_button(("info", usize::from(open)), Icon::Info, open, t)
        .tooltip(tip(
            super::super::strings::chrome::media_info_label(loc),
            m.key_hint("toggle_info"),
        ))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_info(&ToggleInfo, w, cx);
        }))
        .into_any_element()
}

pub(super) fn render_more_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    kind: Kind,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let more_pop = m.overlays.popover == Some(PopoverKind::More);
    let slot = m.chrome.probes.anchor_more.clone();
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
    let btn = icon_button(("more", usize::from(more_pop)), Icon::More, more_pop, t)
        .tooltip(tip(more_tip, None))
        .on_click(model_listener(model, |this, _, w, cx| {
            this.toggle_popover(PopoverKind::More, w, cx);
        }));
    anchor_wrap(slot, btn).into_any_element()
}

pub(super) fn render_dock_sidebar_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let dir_open = m.sidebar_is_visible();
    let left_side = m.settings().directory_side == Side::Left;
    let slot = m.chrome.probes.anchor_sidebar_toggle.clone();
    let glyph = if left_side {
        Icon::PanelLeft
    } else {
        Icon::PanelRight
    };
    let btn = icon_button(
        (
            "dock-dir",
            usize::from(dir_open) * 2 + usize::from(!left_side),
        ),
        glyph,
        dir_open,
        t,
    )
    .tooltip(tip(
        if dir_open {
            loc.pick("收起侧栏", "Hide Sidebar")
        } else {
            loc.pick("展开侧栏", "Show Sidebar")
        },
        m.key_hint("toggle_directory"),
    ))
    .on_click(model_listener(model, |this, _, w, cx| {
        this.toggle_directory_with_kb(false, w, cx);
    }));
    anchor_wrap(slot, btn).into_any_element()
}

pub(super) fn render_fullscreen_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    t: ThemeTokens,
) -> AnyElement {
    let loc = m.ui_locale();
    let fs = m.is_fullscreen();
    icon_button(
        ("fs-dock", usize::from(fs)),
        if fs {
            Icon::FullscreenExit
        } else {
            Icon::Fullscreen
        },
        false,
        t,
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
    .tooltip(tip(
        if fs {
            loc.pick("退出全屏", "Exit Fullscreen")
        } else {
            loc.pick("全屏播放", "Fullscreen Playback")
        },
        m.key_hint("toggle_fullscreen"),
    ))
    .on_click(model_listener(model, |this, _, w, cx| {
        this.toggle_fullscreen(&ToggleFullscreen, w, cx);
    }))
    .into_any_element()
}
