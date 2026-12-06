//! Floating menus anchored directly to their trigger buttons (`t.radius_lg`),
//! plus playback speed, stream quality variant, and plugin toolbar overflow popovers.

mod more;
mod tracks;

use gpui::{
    AnyElement, App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::player::{SPEED_STEPS, TrackKind};
use iris_core::settings::ResolvedChromeStyle;

use super::WindowShell;
use super::actions::{
    AddTimeMarker, ClearAbLoop, CycleAbLoop, FitImage, JumpToTime, RotateCw, TakeScreenshot,
    ToggleFavorite, ToggleFilmstrip, ToggleHFlip, ToggleImageSize, ToggleInfo, ToggleLoop,
    ToggleMute, ToggleSlideshow, ToggleVFlip,
};
use super::controls::{DockOverflowControl, MAX_VISIBLE_TOOLBAR_BUTTONS};
use super::kit::list_row::{select_row, with_kb_focus_ring};
use super::kit::modal::menu_divider;
use super::kit::tip;
use super::nav::ListCursor;
use super::plugin_ui::overlay::resolve_overlay_color;
use super::plugin_ui::{plugin_icon_svg, visible_status_badge_limit, visible_toolbar_limit};
use super::state::PopoverKind;
use super::views::model_listener;
use crate::assets::Icon;
use crate::theme::{FLOAT_GAP, ThemeFonts, ThemeTokens};

enum PopoverAction {
    ToggleSubtitles,
    SelectSubtitle(i64),
    LoadExternalSubtitle,
    SelectAudioTrack(i64),
    SelectAudioDevice {
        name: String,
        osd_label: String,
    },
    SetSpeed(f64),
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
    ToggleLoop,
    ToggleFavorite,
    FitImage,
    ToggleImageSize,
    ToggleFilmstrip,
    ToggleSlideshow,
    RotateCw,
    ToggleHFlip,
    ToggleVFlip,
    JumpToTime,
    AddTimeMarker,
    CycleAbLoop,
    ClearAbLoop,
    TakeScreenshot,
    ToggleInfo,
    SelectChapter(usize),
}

struct PopoverEntry {
    label: SharedString,
    action: PopoverAction,
    scroll_child: Option<usize>,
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
            div()
                .flex_1()
                .min_w(px(0.))
                .line_clamp(1)
                .text_ellipsis()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(title),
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

pub(super) fn render_popover(
    model: &Entity<WindowShell>,
    kind: PopoverKind,
    fullscreen: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let t = ThemeTokens::of(cx);
    let mono_font = ThemeFonts::of(cx).mono;

    let base_pop_w: f32 = match kind {
        PopoverKind::Speed => 172.,
        PopoverKind::Variants => 204.,
        PopoverKind::PluginOverflow => 236.,
        PopoverKind::More => 276.,
        PopoverKind::Subtitles | PopoverKind::Audio => 284.,
    };
    let base_max_h: f32 = match kind {
        PopoverKind::More | PopoverKind::Audio => 440.,
        PopoverKind::Subtitles => 400.,
        PopoverKind::PluginOverflow => 320.,
        _ => 360.,
    };

    let win_sz = window.viewport_size();
    let vw = f32::from(win_sz.width);
    let vh = f32::from(win_sz.height);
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
    let is_top_anchored = anchor.is_some_and(|ab| {
        let center_y = f32::from(ab.origin.y) + f32::from(ab.size.height) * 0.5;
        center_y < vh * 0.5
    });
    let left_px = anchor.map(|ab| {
        let btn_cx = f32::from(ab.origin.x) + f32::from(ab.size.width) * 0.5;
        let max_l = (vw - pop_w - 8.).max(8.);
        (btn_cx - pop_w * 0.5).clamp(8., max_l)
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
        let floating_offset = if m.floating_dock_active()
            && m.app.effective_chrome_style() == ResolvedChromeStyle::Floating
        {
            8.
        } else {
            0.
        };
        let bottom = anchor.map_or_else(
            || m.effective_dock_height(t).max(f32::from(t.dock_h)) + floating_offset + 8.,
            |ab| (vh - f32::from(ab.origin.y) + 6.).max(8.),
        );
        (bottom, base_max_h.min((vh - bottom - 8.).max(96.)))
    };

    let content = match kind {
        PopoverKind::Subtitles => tracks::render_sub_popover(model, t, cx).into_any_element(),
        PopoverKind::Audio => tracks::render_audio_popover(model, t, cx).into_any_element(),
        PopoverKind::Speed => render_speed_popover(model, t, cx).into_any_element(),
        PopoverKind::More => more::render_more_popover(model, t, window, cx).into_any_element(),
        PopoverKind::Variants => render_variants_popover(model, t, cx).into_any_element(),
        PopoverKind::PluginOverflow => {
            render_plugin_overflow_popover(model, t, window, cx).into_any_element()
        }
    };

    let kb_bar = if matches!(
        kind,
        PopoverKind::Speed | PopoverKind::Variants | PopoverKind::PluginOverflow
    ) || m.overlays.popover_index.is_none()
    {
        None
    } else {
        let entries = m.popover_entries(kind, window);
        ListCursor::clamp(m.overlays.popover_index, entries.len())
            .map(|ix| (ix, entries.len(), entries[ix].label.clone()))
    };

    let mut base = div()
        .id("popover")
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
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .line_clamp(1)
                            .text_ellipsis()
                            .text_size(t.text_sm)
                            .text_color(t.text)
                            .child(format!("▸ {label}")),
                    )
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .font_family(mono_font)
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
            base.right(px(12.))
        }
    };

    div()
        .id("popover-backdrop")
        .absolute()
        .inset_0()
        .on_mouse_down(
            MouseButton::Left,
            model_listener(model, |this, _, _, cx| {
                this.dismiss_popover(cx);
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, |this, _, _, cx| {
                this.dismiss_popover(cx);
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(panel)
}

impl WindowShell {
    pub(super) fn dismiss_popover(&mut self, cx: &mut Context<Self>) {
        self.overlays.popover = None;
        self.overlays.popover_index = None;
        self.touch_dock_if_visible(cx);
    }

    fn popover_entries(&self, kind: PopoverKind, window: &Window) -> Vec<PopoverEntry> {
        let loc = self.ui_locale();
        let mut out = Vec::new();
        match kind {
            PopoverKind::Subtitles => {
                let session = self.playback_view();
                let visible = session.state().subs_visible;
                out.push(PopoverEntry {
                    label: if visible {
                        loc.pick("隐藏字幕", "Hide Subtitles")
                    } else {
                        loc.pick("字幕已关闭", "Subtitles Off")
                    }
                    .into(),
                    action: PopoverAction::ToggleSubtitles,
                    scroll_child: None,
                });
                for (i, tr) in session.tracks_of(TrackKind::Sub).into_iter().enumerate() {
                    out.push(PopoverEntry {
                        label: super::strings::chrome::track_label(loc, tr).into(),
                        action: PopoverAction::SelectSubtitle(tr.id),
                        scroll_child: Some(i),
                    });
                }
                out.push(PopoverEntry {
                    label: loc
                        .pick("+ 加载外挂字幕…", "+ Load External Subtitle…")
                        .into(),
                    action: PopoverAction::LoadExternalSubtitle,
                    scroll_child: None,
                });
            }
            PopoverKind::Audio => {
                let session = self.playback_view();
                let tracks = session.tracks_of(TrackKind::Audio);
                let track_slots = tracks.len().max(1);
                for (i, tr) in tracks.into_iter().enumerate() {
                    out.push(PopoverEntry {
                        label: super::strings::chrome::track_label(loc, tr).into(),
                        action: PopoverAction::SelectAudioTrack(tr.id),
                        scroll_child: Some(i),
                    });
                }
                // Direct children in `#audio-popover-scroll`: track rows (or empty placeholder),
                // then Channels/EQ block (+0), Output Device header (+1), then device rows (+2..).
                for (i, dev) in self.playback().audio_devices().iter().enumerate() {
                    let label = super::strings::chrome::audio_device_label(loc, dev, false);
                    out.push(PopoverEntry {
                        label: label.clone().into(),
                        action: PopoverAction::SelectAudioDevice {
                            name: dev.name.clone(),
                            osd_label: label,
                        },
                        scroll_child: Some(track_slots + 2 + i),
                    });
                }
            }
            PopoverKind::Speed => {
                for (i, &speed) in SPEED_STEPS.iter().enumerate() {
                    out.push(PopoverEntry {
                        label: format!("{speed:.2}×").into(),
                        action: PopoverAction::SetSpeed(speed),
                        scroll_child: Some(i),
                    });
                }
            }
            PopoverKind::Variants => {
                if let Some(meta) = self.plugins().active_stream_meta() {
                    for (i, v) in meta.variants.iter().enumerate() {
                        out.push(PopoverEntry {
                            label: v.label.clone().into(),
                            action: PopoverAction::SelectVariant {
                                id: v.id.clone(),
                                label: v.label.clone(),
                            },
                            scroll_child: Some(i),
                        });
                    }
                }
            }
            PopoverKind::PluginOverflow => {
                let norm_w = self.plugin_slot_norm_width(Some(window));
                let tb_limit = visible_toolbar_limit(norm_w).max(MAX_VISIBLE_TOOLBAR_BUTTONS);
                let st_limit = visible_status_badge_limit(norm_w);
                let overflow_tb: Vec<_> = self
                    .plugins()
                    .toolbar_buttons()
                    .into_iter()
                    .skip(tb_limit)
                    .collect();
                let overflow_st: Vec<_> = self
                    .plugins()
                    .status_badges()
                    .into_iter()
                    .skip(st_limit)
                    .collect();
                let st_actionable: Vec<bool> = overflow_st
                    .iter()
                    .map(|(_, b)| b.action_id.is_some())
                    .collect();
                let (tb_indices, st_indices) =
                    plugin_overflow_scroll_indices(overflow_tb.len(), &st_actionable);
                for ((pid, btn), scroll_ix) in overflow_tb.into_iter().zip(tb_indices) {
                    out.push(PopoverEntry {
                        label: btn.label.clone().into(),
                        action: PopoverAction::PluginToolbar {
                            plugin_id: pid.to_string(),
                            action_id: btn.action_id.clone(),
                        },
                        scroll_child: Some(scroll_ix),
                    });
                }
                for ((pid, badge), scroll_ix) in overflow_st.into_iter().zip(st_indices) {
                    if let (Some(act), Some(child_ix)) = (badge.action_id.as_ref(), scroll_ix) {
                        out.push(PopoverEntry {
                            label: badge.text.clone().into(),
                            action: PopoverAction::PluginToolbar {
                                plugin_id: pid.to_string(),
                                action_id: act.clone(),
                            },
                            scroll_child: Some(child_ix),
                        });
                    }
                }
            }
            PopoverKind::More => {
                let session = self.playback_view();
                let state = session.state();
                let layout = more::compute_more_layout(self, window);
                let mut child_ix = 0usize;

                if layout.has_overflow_rows {
                    // Header child
                    child_ix += 1;
                    let is_fav = session
                        .current_media_uri()
                        .is_some_and(|u| self.catalog().store().is_favorite(&u));
                    for &ctrl in &layout.overflow {
                        match ctrl {
                            DockOverflowControl::Subtitles => {
                                out.push(PopoverEntry {
                                    label: loc.pick("字幕与时间偏移…", "Subtitles & Delay…").into(),
                                    action: PopoverAction::OpenPopover(PopoverKind::Subtitles),
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::AudioTrack => {
                                out.push(PopoverEntry {
                                    label: loc
                                        .pick("音轨与输出设备…", "Audio Tracks & Output…")
                                        .into(),
                                    action: PopoverAction::OpenPopover(PopoverKind::Audio),
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::Speed => {
                                out.push(PopoverEntry {
                                    label: format!(
                                        "{} ({:.2}×)…",
                                        loc.pick("播放速度", "Playback Speed"),
                                        state.speed
                                    )
                                    .into(),
                                    action: PopoverAction::OpenPopover(PopoverKind::Speed),
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::StreamVariant => {
                                if let Some(var_label) = more::active_stream_variant_label(self) {
                                    out.push(PopoverEntry {
                                        label: format!(
                                            "{} ({var_label})…",
                                            loc.pick("清晰度", "Quality")
                                        )
                                        .into(),
                                        action: PopoverAction::OpenPopover(PopoverKind::Variants),
                                        scroll_child: Some(child_ix),
                                    });
                                    child_ix += 1;
                                }
                            }
                            DockOverflowControl::Volume => {
                                let silent = state.muted || state.volume <= 0.5;
                                out.push(PopoverEntry {
                                    label: if silent {
                                        loc.pick("取消静音", "Unmute")
                                    } else {
                                        loc.pick("静音", "Mute")
                                    }
                                    .into(),
                                    action: PopoverAction::ToggleMute,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::Loop => {
                                out.push(PopoverEntry {
                                    label: if state.loop_file {
                                        loc.pick("关闭单曲循环", "Disable Loop")
                                    } else {
                                        loc.pick("单曲循环", "Loop")
                                    }
                                    .into(),
                                    action: PopoverAction::ToggleLoop,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::Favorite => {
                                out.push(PopoverEntry {
                                    label: if is_fav {
                                        loc.pick("取消收藏", "Remove Favorite")
                                    } else {
                                        loc.pick("收藏", "Favorite")
                                    }
                                    .into(),
                                    action: PopoverAction::ToggleFavorite,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::MediaInfo => {
                                out.push(PopoverEntry {
                                    label: super::strings::chrome::media_info_label(loc).into(),
                                    action: PopoverAction::ToggleInfo,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::PluginToolbar => {
                                for (pid, btn) in self.plugins().toolbar_buttons() {
                                    out.push(PopoverEntry {
                                        label: btn.label.clone().into(),
                                        action: PopoverAction::PluginToolbar {
                                            plugin_id: pid.to_string(),
                                            action_id: btn.action_id.clone(),
                                        },
                                        scroll_child: Some(child_ix),
                                    });
                                    child_ix += 1;
                                }
                            }
                            DockOverflowControl::PhotoFit => {
                                out.push(PopoverEntry {
                                    label: loc.pick("适应窗口", "Fit to Window").into(),
                                    action: PopoverAction::FitImage,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::PhotoActualSize => {
                                out.push(PopoverEntry {
                                    label: loc.pick("原始大小 (1:1)", "Actual Size (1:1)").into(),
                                    action: PopoverAction::ToggleImageSize,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::PhotoRotateCw => {
                                out.push(PopoverEntry {
                                    label: super::strings::actions::action_title(loc, "rotate_cw")
                                        .into(),
                                    action: PopoverAction::RotateCw,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::PhotoFlipH => {
                                out.push(PopoverEntry {
                                    label: super::strings::actions::action_title(
                                        loc,
                                        "toggle_hflip",
                                    )
                                    .into(),
                                    action: PopoverAction::ToggleHFlip,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                            DockOverflowControl::PhotoFilmstrip => {
                                let on = self.settings().photo_filmstrip;
                                out.push(PopoverEntry {
                                    label: if on {
                                        loc.pick("隐藏缩略图条", "Hide Filmstrip")
                                    } else {
                                        loc.pick("显示缩略图条", "Show Filmstrip")
                                    }
                                    .into(),
                                    action: PopoverAction::ToggleFilmstrip,
                                    scroll_child: Some(child_ix),
                                });
                                child_ix += 1;
                            }
                        }
                    }
                    // Trailing divider child
                    child_ix += 1;
                }

                if layout.is_video {
                    // Aspect / Deinterlace block
                    child_ix += 1;
                }
                if layout.is_photo {
                    // Slideshow header child
                    child_ix += 1;
                    let active = self.catalog_ui.slideshow.is_active();
                    out.push(PopoverEntry {
                        label: if active {
                            loc.pick("暂停幻灯片", "Pause Slideshow")
                        } else {
                            loc.pick("开始幻灯片", "Start Slideshow")
                        }
                        .into(),
                        action: PopoverAction::ToggleSlideshow,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                    // Slideshow interval block
                    child_ix += 1;
                }
                if layout.is_visual {
                    // Video EQ block
                    child_ix += 1;
                }
                if layout.show_lower_rot {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "rotate_cw").into(),
                        action: PopoverAction::RotateCw,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                }
                if layout.show_lower_hflip {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "toggle_hflip").into(),
                        action: PopoverAction::ToggleHFlip,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                }
                if layout.show_lower_vflip {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "toggle_vflip").into(),
                        action: PopoverAction::ToggleVFlip,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                }
                if layout.can_jump_time {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "jump_to_time").into(),
                        action: PopoverAction::JumpToTime,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "add_time_marker").into(),
                        action: PopoverAction::AddTimeMarker,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                    let ab_both = state.ab_start.is_some() && state.ab_end.is_some();
                    out.push(PopoverEntry {
                        label: more::ab_loop_primary_label(loc, state.ab_start, state.ab_end)
                            .into(),
                        action: if ab_both {
                            PopoverAction::ClearAbLoop
                        } else {
                            PopoverAction::CycleAbLoop
                        },
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                    if state.ab_start.is_some() && state.ab_end.is_none() {
                        out.push(PopoverEntry {
                            label: super::strings::actions::action_title(loc, "clear_ab_loop")
                                .into(),
                            action: PopoverAction::ClearAbLoop,
                            scroll_child: Some(child_ix),
                        });
                        child_ix += 1;
                    }
                }
                if layout.show_lower_shot {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "take_screenshot").into(),
                        action: PopoverAction::TakeScreenshot,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                }
                if layout.show_lower_info {
                    out.push(PopoverEntry {
                        label: super::strings::chrome::media_info_label(loc).into(),
                        action: PopoverAction::ToggleInfo,
                        scroll_child: Some(child_ix),
                    });
                    child_ix += 1;
                }
                if !state.chapters.is_empty() {
                    // Chapters header child
                    child_ix += 1;
                    for (i, ch) in state.chapters.iter().enumerate() {
                        out.push(PopoverEntry {
                            label: super::strings::chrome::chapter_title(loc, i, &ch.title).into(),
                            action: PopoverAction::SelectChapter(i),
                            scroll_child: Some(child_ix),
                        });
                        child_ix += 1;
                    }
                }
            }
        }
        out
    }

    fn execute_popover_action(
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
            PopoverAction::ToggleLoop => self.toggle_loop(&ToggleLoop, window, cx),
            PopoverAction::ToggleFavorite => self.toggle_favorite(&ToggleFavorite, window, cx),
            PopoverAction::FitImage => self.fit_image(&FitImage, window, cx),
            PopoverAction::ToggleImageSize => {
                self.toggle_image_size(&ToggleImageSize, window, cx);
            }
            PopoverAction::ToggleFilmstrip => self.toggle_filmstrip(&ToggleFilmstrip, window, cx),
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
        }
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

fn render_speed_popover(model: &Entity<WindowShell>, t: ThemeTokens, cx: &App) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let current = m.playback_view().state().speed;
    let focused_ix = m.overlays.popover_index;
    let speed_hint = m.paired_key_hint("speed_down", "speed_up");
    let rows = SPEED_STEPS.iter().copied().enumerate().map(|(i, speed)| {
        let active = (current - speed).abs() < 0.02;
        let kb_focus = focused_ix == Some(i);
        select_row(
            ("speed-opt", i),
            format!("{speed:.2}×"),
            None,
            active,
            kb_focus,
            true,
            t,
            cx,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let out = this.app.playback_mut().set_speed(speed);
            this.dismiss_popover(cx);
            this.apply_playback_action(out, cx);
            this.notify_ui(cx);
        }))
    });

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("播放速度", "Playback Speed"),
            speed_hint,
            t,
            cx,
        ))
        .child(
            div()
                .id("speed-list")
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
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let (variants, active_var) = match m.plugins().active_stream_meta() {
        Some(meta) => (meta.variants.clone(), meta.active_variant.clone()),
        None => (Vec::new(), None),
    };
    let has_variants = !variants.is_empty();

    let focused_ix = m.overlays.popover_index;
    let rows = variants.into_iter().enumerate().map(|(i, v)| {
        let active = match active_var.as_deref() {
            Some(cur) => cur == v.id,
            None => i == 0,
        };
        let kb_focus = focused_ix == Some(i);
        let vid = v.id.clone();
        let vlabel = v.label.clone();
        select_row(
            ("variant-opt", i),
            vlabel.clone(),
            None,
            active,
            kb_focus,
            true,
            t,
            cx,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let loc = this.ui_locale();
            this.switch_stream_variant(&vid, cx);
            this.show_osd(format!("{} · {vlabel}", loc.pick("清晰度", "Quality")), cx);
            this.notify_ui(cx);
        }))
    });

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
                .children(rows)
                .when(!has_variants, |d| {
                    d.child(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(loc.pick(
                                "当前流没有可切换的清晰度档位",
                                "No switchable quality variants for this stream",
                            )),
                    )
                }),
        )
}

fn plugin_overflow_scroll_indices(
    toolbar_count: usize,
    status_actionable: &[bool],
) -> (Vec<usize>, Vec<Option<usize>>) {
    let has_both = toolbar_count > 0 && !status_actionable.is_empty();
    let mut child_ix = 0usize;
    let mut tb_indices = Vec::with_capacity(toolbar_count);
    if toolbar_count > 0 {
        if has_both {
            child_ix += 1;
        }
        for _ in 0..toolbar_count {
            tb_indices.push(child_ix);
            child_ix += 1;
        }
    }
    if has_both {
        child_ix += 1;
    }
    let mut st_indices = Vec::with_capacity(status_actionable.len());
    if !status_actionable.is_empty() {
        if has_both {
            child_ix += 1;
        }
        for &actionable in status_actionable {
            st_indices.push(actionable.then_some(child_ix));
            child_ix += 1;
        }
    }
    (tb_indices, st_indices)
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
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let mono_font = ThemeFonts::of(cx).mono;
    let focused_ix = m.overlays.popover_index;
    let norm_w = m.plugin_slot_norm_width(Some(window));
    let tb_limit = visible_toolbar_limit(norm_w).max(MAX_VISIBLE_TOOLBAR_BUTTONS);
    let st_limit = visible_status_badge_limit(norm_w);
    let toolbar_items: Vec<(String, iris_api::ToolbarButton)> = m
        .plugins()
        .toolbar_buttons()
        .into_iter()
        .skip(tb_limit)
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    let status_items: Vec<(String, iris_api::StatusBadge)> = m
        .plugins()
        .status_badges()
        .into_iter()
        .skip(st_limit)
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    let has_tb = !toolbar_items.is_empty();
    let has_st = !status_items.is_empty();
    let has_both = has_tb && has_st;

    let header_title = match (has_tb, has_st) {
        (true, true) => loc.pick("更多插件操作与状态", "More Plugin Actions & Status"),
        (false, true) => loc.pick("插件状态", "Plugin Status"),
        _ => loc.pick("更多插件操作", "More Plugin Actions"),
    };

    let mut children: Vec<AnyElement> = Vec::new();
    let mut entry_ix = 0usize;

    if has_tb {
        if has_both {
            children.push(plugin_overflow_section_header(
                loc.pick("工具栏操作", "Toolbar Actions"),
                t,
            ));
        }
        for (pid, btn) in toolbar_items {
            let kb_focused = focused_ix == Some(entry_ix);
            entry_ix += 1;
            let active_accent = btn.active || btn.accent;
            let custom_col = btn.color.as_ref().map(|c| resolve_overlay_color(c, 1.0, t));
            let text_col = custom_col.unwrap_or(if active_accent { t.accent } else { t.text });
            let icon_col = custom_col.unwrap_or(if active_accent { t.accent } else { t.text_dim });
            let icon_path = btn
                .icon
                .as_deref()
                .and_then(crate::assets::custom_icon_path)
                .unwrap_or_else(|| crate::assets::icon_path(Icon::Puzzle));
            let stable_id = SharedString::from(format!("plugin-tb-ov:{pid}:{}", btn.id));
            let act = btn.action_id;
            let row = with_kb_focus_ring(
                div()
                    .id(stable_id)
                    .h(t.row_h)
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
                    .when_some(btn.tooltip.filter(|s| !s.is_empty()), |d, tip_str| {
                        d.tooltip(tip(tip_str, None))
                    })
                    .child(plugin_icon_svg(icon_path, 14., icon_col))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .line_clamp(1)
                            .text_ellipsis()
                            .child(btn.label),
                    ),
                kb_focused,
                t,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.dismiss_popover(cx);
                this.invoke_plugin_action(&pid, &act, w, cx);
            }));
            children.push(row.into_any_element());
        }
    }

    if has_both {
        children.push(menu_divider(t).into_any_element());
    }

    if has_st {
        if has_both {
            children.push(plugin_overflow_section_header(
                loc.pick("插件状态", "Plugin Status"),
                t,
            ));
        }
        for (pid, badge) in status_items {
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
            let base = div()
                .id(stable_id)
                .h(t.row_h)
                .w_full()
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(8.))
                .rounded(t.radius_sm)
                .font_family(mono_font.clone())
                .text_size(t.text_sm)
                .text_color(text_col)
                .tooltip(tip(tip_str, None))
                .child(div().flex_none().size(px(6.)).bg(dot_col))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(badge.text),
                );
            if let Some(act) = badge.action_id {
                let kb_focused = focused_ix == Some(entry_ix);
                entry_ix += 1;
                let row = with_kb_focus_ring(
                    base.cursor_pointer()
                        .hover(|s| s.bg(t.hover))
                        .active(|s| s.bg(t.selected))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                    kb_focused,
                    t,
                )
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.dismiss_popover(cx);
                    this.invoke_plugin_action(&pid, &act, w, cx);
                }));
                children.push(row.into_any_element());
            } else {
                children.push(base.cursor_default().into_any_element());
            }
        }
    }

    let empty = children.is_empty();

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
                .children(children)
                .when(empty, |d| {
                    d.child(
                        div()
                            .px(px(8.))
                            .py(px(8.))
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(loc.pick("没有更多插件项", "No overflow plugin items")),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::plugin_overflow_scroll_indices;

    #[test]
    fn plugin_overflow_scroll_indices_align_with_direct_dom_children() {
        // Toolbar only: direct children 0..3.
        assert_eq!(
            plugin_overflow_scroll_indices(3, &[]),
            (vec![0, 1, 2], vec![])
        );
        // Statuses only (mixed clickable & read-only): children 0, 1, 2 -> actionable at 0 and 2.
        assert_eq!(
            plugin_overflow_scroll_indices(0, &[true, false, true]),
            (vec![], vec![Some(0), None, Some(2)])
        );
        // Both toolbar (2) and statuses (3):
        // 0: Toolbar header, 1..=2: toolbar rows, 3: divider, 4: Status header, 5..=7: status rows.
        assert_eq!(
            plugin_overflow_scroll_indices(2, &[false, true, true]),
            (vec![1, 2], vec![None, Some(6), Some(7)])
        );
        // Empty.
        assert_eq!(plugin_overflow_scroll_indices(0, &[]), (vec![], vec![]));
    }
}
