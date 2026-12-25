//! Subtitle track & delay popover (`kit::form::stepper`) and audio track /
//! output device selection popover, driven by a single [`PopoverModel`] source of truth.

use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, div, px,
};
use iris_app::UiLocale;
use iris_app::playback::{audio_channels_label, audio_eq_preset_label};
use iris_core::player::{AudioDevice, SubtitleSlot, Track, TrackKind};
use iris_core::settings::{
    AudioChannelsMode, AudioEqPreset, DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS,
    DEFAULT_SUB_POS, DEFAULT_SUB_SCALE, MAX_AUDIO_DELAY, MAX_SECONDARY_SUB_GAP, MAX_SUB_DELAY,
    MAX_SUB_POS, MAX_SUB_SCALE, MIN_SECONDARY_SUB_GAP, MIN_SUB_POS, MIN_SUB_SCALE,
};

use super::super::WindowShell;
use super::super::kit::form::{StepAvailability, chip_button, segmented, stepper_for, toggle};
use super::super::kit::list_row::{select_row, with_kb_focus_ring};
use super::super::kit::tip;
use super::super::strings::settings::media as settings_media;
use super::super::views::model_listener;
use super::{
    FixedAction, POPOVER_ROW_PAD_X, PopoverAction, PopoverModel, RenderAction, RenderScrollNode,
    ScrollNode, popover_header,
};
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};

const TRACK_ADJ_PAD_Y: f32 = 6.;
const TRACK_ADJ_GAP: f32 = 6.;
const SUB_LIST_MAX_H: f32 = 320.;
const AUDIO_GROUP_GAP: f32 = 5.;

fn track_adjustment_row(label: &'static str, t: ThemeTokens) -> gpui::Div {
    div()
        .py(px(TRACK_ADJ_PAD_Y))
        .flex_none()
        .px(px(POPOVER_ROW_PAD_X))
        .flex()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap(px(TRACK_ADJ_GAP))
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .child(label),
        )
}

pub(super) enum SubStatic {
    Header { slot: SubtitleSlot },
    Empty,
    SecondaryPosition,
}

pub(super) enum SubAction {
    Clear {
        slot: SubtitleSlot,
        active: bool,
    },
    Track {
        id: i64,
        slot: SubtitleSlot,
        active: bool,
    },
    LoadExternal {
        slot: SubtitleSlot,
    },
}

pub(super) enum AudioStatic {
    EmptyTracks,
    ChannelsAndEq,
    OutputDeviceHeader,
}

pub(super) enum AudioAction {
    VolumeBoost { enabled: bool },
    Track { id: i64, active: bool },
    Device { index: usize, active: bool },
}

fn audio_volume_boost_label(loc: UiLocale) -> &'static str {
    loc.pick("音量增益放大 (最高 200%)", "Volume Boost (up to 200%)")
}

fn audio_channels_options(loc: UiLocale) -> [(&'static str, AudioChannelsMode); 3] {
    [
        (
            audio_channels_label(loc, AudioChannelsMode::AutoSafe),
            AudioChannelsMode::AutoSafe,
        ),
        (
            audio_channels_label(loc, AudioChannelsMode::Stereo),
            AudioChannelsMode::Stereo,
        ),
        (
            audio_channels_label(loc, AudioChannelsMode::Mono),
            AudioChannelsMode::Mono,
        ),
    ]
}

pub(super) fn build_sub_model(m: &WindowShell) -> PopoverModel<SubStatic, SubAction> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let primary_visible = state.subs_visible;
    let secondary_id = state.secondary_sub.parse::<i64>().ok();
    let secondary_visible = secondary_id.is_some() && state.secondary_subs_visible;
    let tracks = session.tracks_of(TrackKind::Sub);

    let mut scroll_nodes = Vec::new();
    for slot in [SubtitleSlot::Primary, SubtitleSlot::Secondary] {
        let visible = match slot {
            SubtitleSlot::Primary => primary_visible,
            SubtitleSlot::Secondary => secondary_visible,
        };
        let (clear_label, load_label) = match slot {
            SubtitleSlot::Primary => (
                if visible {
                    loc.pick("关闭主字幕", "Turn Off Primary Subtitles")
                } else {
                    loc.pick("主字幕已关闭", "Primary Subtitles Off")
                },
                loc.pick("+ 加载主字幕文件…", "+ Load Primary Subtitle…"),
            ),
            SubtitleSlot::Secondary => (
                if visible {
                    loc.pick("关闭副字幕", "Turn Off Secondary Subtitles")
                } else {
                    loc.pick("副字幕已关闭", "Secondary Subtitles Off")
                },
                loc.pick("+ 加载副字幕文件…", "+ Load Secondary Subtitle…"),
            ),
        };
        scroll_nodes.push(ScrollNode::Static(SubStatic::Header { slot }));
        let clear_action = match slot {
            SubtitleSlot::Primary => PopoverAction::ClearSubtitleSlot(SubtitleSlot::Primary),
            SubtitleSlot::Secondary => PopoverAction::ClearSubtitleSlot(SubtitleSlot::Secondary),
        };
        scroll_nodes.push(ScrollNode::Action {
            label: clear_label.into(),
            action: clear_action,
            row: SubAction::Clear {
                slot,
                active: !visible,
            },
        });
        if tracks.is_empty() {
            scroll_nodes.push(ScrollNode::Static(SubStatic::Empty));
        } else {
            for tr in &tracks {
                let id = tr.id;
                let (action, active) = match slot {
                    SubtitleSlot::Primary => (
                        PopoverAction::SelectSubtitle(id),
                        primary_visible && tr.selected,
                    ),
                    SubtitleSlot::Secondary => (
                        PopoverAction::SelectSecondarySubtitle(id),
                        secondary_visible && secondary_id == Some(id),
                    ),
                };
                scroll_nodes.push(ScrollNode::Action {
                    label: super::super::strings::chrome::track_label(loc, tr).into(),
                    action,
                    row: SubAction::Track { id, slot, active },
                });
            }
        }
        scroll_nodes.push(ScrollNode::Action {
            label: load_label.into(),
            action: PopoverAction::LoadExternalSubtitle(slot),
            row: SubAction::LoadExternal { slot },
        });
        if matches!(slot, SubtitleSlot::Secondary) {
            scroll_nodes.push(ScrollNode::Static(SubStatic::SecondaryPosition));
        }
    }

    PopoverModel {
        leading_fixed: Vec::new(),
        scroll_nodes,
        trailing_fixed: Vec::new(),
    }
}

pub(super) fn build_audio_model(m: &WindowShell) -> PopoverModel<AudioStatic, AudioAction> {
    let loc = m.ui_locale();
    let tracks = m.playback_view().tracks_of(TrackKind::Audio);
    build_audio_model_from_parts(
        loc,
        m.settings().volume_boost,
        &tracks,
        m.playback().audio_devices(),
        &m.settings().audio_device,
    )
}

fn build_audio_model_from_parts(
    loc: UiLocale,
    volume_boost: bool,
    tracks: &[&Track],
    audio_devices: &[AudioDevice],
    current_device: &str,
) -> PopoverModel<AudioStatic, AudioAction> {
    let cur_dev = if current_device.trim().is_empty() {
        "auto"
    } else {
        current_device.trim()
    };

    let leading_fixed = vec![FixedAction {
        label: audio_volume_boost_label(loc).into(),
        action: PopoverAction::ToggleVolumeBoost,
        row: AudioAction::VolumeBoost {
            enabled: volume_boost,
        },
    }];

    let mut scroll_nodes = Vec::new();
    if tracks.is_empty() {
        scroll_nodes.push(ScrollNode::Static(AudioStatic::EmptyTracks));
    } else {
        for tr in tracks {
            let id = tr.id;
            scroll_nodes.push(ScrollNode::Action {
                label: super::super::strings::chrome::track_label(loc, tr).into(),
                action: PopoverAction::SelectAudioTrack(id),
                row: AudioAction::Track {
                    id,
                    active: tr.selected,
                },
            });
        }
    }
    scroll_nodes.push(ScrollNode::Static(AudioStatic::ChannelsAndEq));
    scroll_nodes.push(ScrollNode::Static(AudioStatic::OutputDeviceHeader));

    for (index, dev) in audio_devices.iter().enumerate() {
        let label = super::super::strings::chrome::audio_device_label(loc, dev, false);
        scroll_nodes.push(ScrollNode::Action {
            label: SharedString::from(label.clone()),
            action: PopoverAction::SelectAudioDevice {
                name: dev.name.clone(),
                osd_label: label,
            },
            row: AudioAction::Device {
                index,
                active: dev.name == cur_dev,
            },
        });
    }

    PopoverModel {
        leading_fixed,
        scroll_nodes,
        trailing_fixed: Vec::new(),
    }
}

fn render_sub_row(
    model: &Entity<WindowShell>,
    item: RenderAction<SubAction>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let action = item.action;
    match item.row {
        SubAction::Clear { slot, active } => {
            let id = match slot {
                SubtitleSlot::Primary => "sub-clear-p",
                SubtitleSlot::Secondary => "sub-clear-s",
            };
            select_row(id, item.label, None, active, item.kb_focused, false, t, cx)
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.execute_popover_action(action.clone(), w, cx);
                }))
                .into_any_element()
        }
        SubAction::Track { id, slot, active } => {
            let row_id = match slot {
                SubtitleSlot::Primary => "sub-track-p",
                SubtitleSlot::Secondary => "sub-track-s",
            };
            select_row(
                (row_id, id as usize),
                item.label,
                None,
                active,
                item.kb_focused,
                false,
                t,
                cx,
            )
            .on_click(model_listener(model, move |this, _, w, cx| {
                this.execute_popover_action(action.clone(), w, cx);
            }))
            .into_any_element()
        }
        SubAction::LoadExternal { slot } => {
            let id = match slot {
                SubtitleSlot::Primary => "sub-load-p",
                SubtitleSlot::Secondary => "sub-load-s",
            };
            with_kb_focus_ring(
                div()
                    .id(id)
                    .flex_none()
                    .h(t.row_h)
                    .px(px(POPOVER_ROW_PAD_X))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(t.text_sm)
                    .text_color(t.accent)
                    .hover(|s| s.bg(t.hover))
                    .on_click(model_listener(model, move |this, _, w, cx| {
                        this.execute_popover_action(action.clone(), w, cx);
                    }))
                    .child(item.label),
                item.kb_focused,
                t,
            )
            .into_any_element()
        }
    }
}

fn render_sub_adjustments(
    model: &Entity<WindowShell>,
    delay: f64,
    sub_pos: i64,
    sub_scale: f64,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> [gpui::Div; 3] {
    [
        track_adjustment_row(loc.pick("时间偏移", "Delay"), t).child(stepper_for(
            "sub-delay",
            format!("{delay:+.1}s"),
            StepAvailability::between(delay, -MAX_SUB_DELAY, MAX_SUB_DELAY),
            delay.abs() > 0.001,
            loc,
            t,
            cx,
            model_listener(model, |this, _, _, cx| {
                let out = this.app.playback_mut().adjust_sub_delay(-0.1);
                this.apply_playback_action(out, cx);
                this.notify_ui(cx);
            }),
            model_listener(model, |this, _, _, cx| {
                let out = this.app.playback_mut().adjust_sub_delay(0.1);
                this.apply_playback_action(out, cx);
                this.notify_ui(cx);
            }),
            model_listener(model, |this, _, _, cx| {
                let out = this.app.playback_mut().reset_sub_delay();
                this.apply_playback_action(out, cx);
                this.notify_ui(cx);
            }),
        )),
        track_adjustment_row(loc.pick("垂直位置", "Position"), t).child(stepper_for(
            "sub-pos",
            format!("{sub_pos}%"),
            StepAvailability::between(sub_pos, MIN_SUB_POS, MAX_SUB_POS),
            sub_pos != DEFAULT_SUB_POS,
            loc,
            t,
            cx,
            model_listener(model, |this, _, _, cx| {
                let (out, wb) = this.app.step_sub_pos(-5);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }),
            model_listener(model, |this, _, _, cx| {
                let (out, wb) = this.app.step_sub_pos(5);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }),
            model_listener(model, |this, _, _, cx| {
                let (out, wb) = this.app.reset_sub_pos();
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }),
        )),
        track_adjustment_row(loc.pick("字幕缩放", "Scale"), t).child(stepper_for(
            "sub-scale",
            format!("{sub_scale:.2}×"),
            StepAvailability::between(sub_scale, MIN_SUB_SCALE, MAX_SUB_SCALE),
            (sub_scale - DEFAULT_SUB_SCALE).abs() > 0.01,
            loc,
            t,
            cx,
            model_listener(model, |this, _, _, cx| {
                let wb = this.app.step_sub_scale(-0.1);
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }),
            model_listener(model, |this, _, _, cx| {
                let wb = this.app.step_sub_scale(0.1);
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }),
            model_listener(model, |this, _, _, cx| {
                let wb = this.app.reset_sub_scale();
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }),
        )),
    ]
}

fn secondary_sub_pos_row(
    model: &Entity<WindowShell>,
    value: i64,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> gpui::Div {
    track_adjustment_row(loc.pick("副字幕位置", "Secondary Position"), t).child(stepper_for(
        "secondary-sub-pos",
        format!("{value}%"),
        StepAvailability::between(value, MIN_SUB_POS, MAX_SUB_POS),
        value != DEFAULT_SECONDARY_SUB_POS,
        loc,
        t,
        cx,
        model_listener(model, |this, _, _, cx| {
            let (out, wb) = this.app.step_secondary_sub_pos(-5);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, None, cx);
            this.notify_ui(cx);
        }),
        model_listener(model, |this, _, _, cx| {
            let (out, wb) = this.app.step_secondary_sub_pos(5);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, None, cx);
            this.notify_ui(cx);
        }),
        model_listener(model, |this, _, _, cx| {
            let (out, wb) = this.app.reset_secondary_sub_pos();
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, None, cx);
            this.notify_ui(cx);
        }),
    ))
}

fn secondary_sub_gap_row(
    model: &Entity<WindowShell>,
    value: i64,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> gpui::Div {
    track_adjustment_row(loc.pick("副字幕间距", "Secondary Gap"), t).child(stepper_for(
        "secondary-sub-gap",
        format!("{value}%"),
        StepAvailability::between(value, MIN_SECONDARY_SUB_GAP, MAX_SECONDARY_SUB_GAP),
        value != DEFAULT_SECONDARY_SUB_GAP,
        loc,
        t,
        cx,
        model_listener(model, |this, _, _, cx| {
            let (out, wb) = this.app.step_secondary_sub_gap(-1);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, None, cx);
            this.notify_ui(cx);
        }),
        model_listener(model, |this, _, _, cx| {
            let (out, wb) = this.app.step_secondary_sub_gap(1);
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, None, cx);
            this.notify_ui(cx);
        }),
        model_listener(model, |this, _, _, cx| {
            let (out, wb) = this.app.reset_secondary_sub_gap();
            this.apply_playback_action(out, cx);
            this.apply_workbench_changes(wb, None, cx);
            this.notify_ui(cx);
        }),
    ))
}

pub(super) fn render_sub_popover(
    model: &Entity<WindowShell>,
    sub_model: PopoverModel<SubStatic, SubAction>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let delay = state.sub_delay;
    let sub_pos = m.settings().sub_pos;
    let sub_scale = m.settings().sub_scale;
    let (_, subtitle_geometry_hint) = settings_media::sub_scale_copy(loc);
    let focused_ix = m.overlays.popover_index;
    let scroll_handle = m.overlays.menu_scroll.clone();
    let sub_hint = m.key_hint("cycle_sub");

    let parts = sub_model.into_render_parts(focused_ix);
    let scroll_children: Vec<AnyElement> = parts
        .scroll
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Static(SubStatic::Header { slot }) => {
                section_header(loc, slot, t).into_any_element()
            }
            RenderScrollNode::Static(SubStatic::Empty) => div()
                .w_full()
                .flex_none()
                .px(px(POPOVER_ROW_PAD_X))
                .py(px(SPACE_XS))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(loc.pick("当前媒体没有字幕轨", "No subtitle tracks"))
                .into_any_element(),
            RenderScrollNode::Static(SubStatic::SecondaryPosition) => {
                if m.settings().secondary_sub_follow_primary {
                    secondary_sub_gap_row(model, m.settings().secondary_sub_gap, loc, t, cx)
                        .into_any_element()
                } else {
                    secondary_sub_pos_row(model, m.settings().secondary_sub_pos, loc, t, cx)
                        .into_any_element()
                }
            }
            RenderScrollNode::Action(item) => render_sub_row(model, item, t, cx),
        })
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("字幕轨道", "Subtitles"),
            sub_hint,
            t,
            cx,
        ))
        .children(render_sub_adjustments(
            model, delay, sub_pos, sub_scale, loc, t, cx,
        ))
        .child(
            div()
                .id("sub-geometry-hint")
                .w_full()
                .flex_none()
                .px(px(POPOVER_ROW_PAD_X))
                .py(px(SPACE_XS))
                .text_size(t.text_xs)
                .text_color(t.text_faint)
                .child(subtitle_geometry_hint),
        )
        .child(
            div()
                .id("sub-list")
                .flex_1()
                .min_h_0()
                .max_h(px(SUB_LIST_MAX_H))
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .pt(px(SPACE_XS))
                .flex()
                .flex_col()
                .children(scroll_children)
                .child(div().w_full().h(px(SPACE_XS)).flex_none()),
        )
}

fn section_header(loc: UiLocale, slot: SubtitleSlot, t: ThemeTokens) -> gpui::Div {
    let title = match slot {
        SubtitleSlot::Primary => loc.pick("主字幕", "Primary Subtitles"),
        SubtitleSlot::Secondary => loc.pick("副字幕", "Secondary Subtitles"),
    };
    div()
        .w_full()
        .flex_none()
        .mt(px(SPACE_XS))
        .px(px(POPOVER_ROW_PAD_X))
        .py(px(SPACE_XS))
        .border_t_1()
        .border_color(t.line)
        .text_size(t.text_xs)
        .text_color(t.text_dim)
        .child(title)
}

pub(super) fn render_audio_popover(
    model: &Entity<WindowShell>,
    audio_model: PopoverModel<AudioStatic, AudioAction>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let audio_delay = m.playback_view().state().audio_delay;
    let audio_channels = m.settings().audio_channels;
    let audio_eq = m.settings().audio_eq_preset;
    let focused_ix = m.overlays.popover_index;
    let scroll_handle = m.overlays.menu_scroll.clone();
    let audio_hint = m.key_hint("cycle_audio");
    let channel_opts = audio_channels_options(loc);

    let parts = audio_model.into_render_parts(focused_ix);
    let (_, boost_hint) = settings_media::volume_boost_copy(loc);

    let volume_boost_row = parts.leading.into_iter().next().and_then(|item| {
        let AudioAction::VolumeBoost { enabled } = item.row else {
            return None;
        };
        let action = item.action;
        let row_action = action.clone();
        Some(with_kb_focus_ring(
            div()
                .id("audio-vol-boost-row")
                .py(px(TRACK_ADJ_PAD_Y))
                .flex_none()
                .px(px(POPOVER_ROW_PAD_X))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(TRACK_ADJ_GAP))
                .border_b_1()
                .border_color(t.line)
                .cursor_pointer()
                .hover(|s| s.bg(t.hover))
                .tooltip(tip(boost_hint, None))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(model_listener(model, move |this, _, w, cx| {
                    this.execute_popover_action(row_action.clone(), w, cx);
                }))
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(if enabled { t.text } else { t.text_dim })
                        .child(item.label),
                )
                .child(toggle(
                    "pop-vol-boost",
                    enabled,
                    t,
                    None,
                    model_listener(model, move |this, _, w, cx| {
                        this.execute_popover_action(action.clone(), w, cx);
                    }),
                )),
            item.kb_focused,
            t,
        ))
    });

    let scroll_children: Vec<AnyElement> = parts
        .scroll
        .into_iter()
        .filter_map(|node| match node {
            RenderScrollNode::Action(item) => {
                let action = item.action;
                match item.row {
                    AudioAction::VolumeBoost { .. } => None,
                    AudioAction::Track { id, active } => Some(
                        select_row(
                            ("audio-track", id as usize),
                            item.label,
                            None,
                            active,
                            item.kb_focused,
                            false,
                            t,
                            cx,
                        )
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            this.execute_popover_action(action.clone(), w, cx);
                        }))
                        .into_any_element(),
                    ),
                    AudioAction::Device { index, active } => Some(
                        select_row(
                            ("audio-dev", index),
                            item.label,
                            None,
                            active,
                            item.kb_focused,
                            false,
                            t,
                            cx,
                        )
                        .text_size(t.text_sm)
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            this.execute_popover_action(action.clone(), w, cx);
                        }))
                        .into_any_element(),
                    ),
                }
            }
            RenderScrollNode::Static(AudioStatic::EmptyTracks) => Some(
                div()
                    .w_full()
                    .flex_none()
                    .px(px(POPOVER_ROW_PAD_X))
                    .py(px(SPACE_SM))
                    .text_size(t.text_sm)
                    .text_color(t.text_faint)
                    .child(loc.pick("当前媒体没有音轨", "No audio tracks in current media"))
                    .into_any_element(),
            ),
            RenderScrollNode::Static(AudioStatic::ChannelsAndEq) => {
                let audio_eq_chips =
                    AudioEqPreset::ALL
                        .into_iter()
                        .enumerate()
                        .map(|(i, preset)| {
                            let active = audio_eq == preset;
                            chip_button(
                                ("audio-eq", i),
                                audio_eq_preset_label(loc, preset),
                                active,
                                t,
                            )
                            .px(px(TRACK_ADJ_GAP))
                            .text_size(t.text_xs)
                            .on_click(model_listener(
                                model,
                                move |this, _, _, cx| {
                                    let (out, wb) = this.app.set_audio_eq_preset(preset);
                                    this.apply_playback_action(out, cx);
                                    this.apply_workbench_changes(wb, None, cx);
                                },
                            ))
                        });
                Some(
                    div()
                        .w_full()
                        .flex_none()
                        .mt(px(SPACE_XS))
                        .border_t_1()
                        .border_color(t.line)
                        .px(px(POPOVER_ROW_PAD_X))
                        .py(px(SPACE_SM))
                        .flex()
                        .flex_col()
                        .gap(px(SPACE_SM))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(AUDIO_GROUP_GAP))
                                .child(
                                    div()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(loc.pick("声道输出", "Channels")),
                                )
                                .child(segmented(
                                    "pop-audio-channels",
                                    &channel_opts,
                                    audio_channels,
                                    t,
                                    model,
                                    |this, mode, _, cx| {
                                        let (out, wb) = this.app.set_audio_channels(mode);
                                        this.apply_playback_action(out, cx);
                                        this.apply_workbench_changes(wb, None, cx);
                                    },
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(AUDIO_GROUP_GAP))
                                .child(
                                    div()
                                        .text_size(t.text_xs)
                                        .text_color(t.text_dim)
                                        .child(loc.pick("音效预设", "Audio EQ")),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(SPACE_XS))
                                        .children(audio_eq_chips),
                                ),
                        )
                        .into_any_element(),
                )
            }
            RenderScrollNode::Static(AudioStatic::OutputDeviceHeader) => Some(
                div()
                    .w_full()
                    .flex_none()
                    .border_t_1()
                    .border_color(t.line)
                    .min_h(t.control_h_sm)
                    .px(px(POPOVER_ROW_PAD_X))
                    .flex()
                    .items_center()
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .child(loc.pick("音频输出设备", "Output Device"))
                    .into_any_element(),
            ),
        })
        .collect();

    div()
        .w_full()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("音轨", "Audio Tracks"),
            audio_hint,
            t,
            cx,
        ))
        .children(volume_boost_row)
        .child(
            track_adjustment_row(loc.pick("音画同步", "A/V Sync"), t).child(stepper_for(
                "audio-delay",
                format!("{audio_delay:+.2}s"),
                StepAvailability::between(audio_delay, -MAX_AUDIO_DELAY, MAX_AUDIO_DELAY),
                audio_delay.abs() > 0.001,
                loc,
                t,
                cx,
                model_listener(model, |this, _, _, cx| {
                    let out = this.app.playback_mut().adjust_audio_delay(-0.05);
                    this.apply_playback_action(out, cx);
                    this.notify_ui(cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    let out = this.app.playback_mut().adjust_audio_delay(0.05);
                    this.apply_playback_action(out, cx);
                    this.notify_ui(cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    let out = this.app.playback_mut().reset_audio_delay();
                    this.apply_playback_action(out, cx);
                    this.notify_ui(cx);
                }),
            )),
        )
        .child(
            div()
                .id("audio-popover-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .pt(px(SPACE_XS))
                .flex()
                .flex_col()
                .children(scroll_children)
                .child(div().w_full().h(px(SPACE_XS)).flex_none()),
        )
}

#[cfg(test)]
mod tests {
    use iris_app::UiLocale;
    use iris_core::player::{AudioDevice, Track, TrackKind};
    use iris_core::settings::BOOST_MAX_VOLUME;

    use super::{
        AudioAction, PopoverAction, audio_volume_boost_label, build_audio_model_from_parts,
        settings_media,
    };

    #[test]
    fn audio_popover_surfaces_volume_boost_toggle_at_leading_fixed_slot() {
        let track = Track {
            id: 1,
            kind: TrackKind::Audio,
            title: "English".into(),
            lang: "en".into(),
            codec: "aac".into(),
            selected: true,
            external: false,
            external_path: None,
            is_text_codec: false,
        };
        let devices = vec![AudioDevice {
            name: "auto".into(),
            description: "Auto".into(),
        }];

        let off_model =
            build_audio_model_from_parts(UiLocale::ZhHans, false, &[&track], &devices, "auto");
        let off_entries = off_model.entries();
        assert_eq!(off_entries.len(), 3);
        assert_eq!(off_entries[0].action, PopoverAction::ToggleVolumeBoost);
        assert_eq!(off_entries[0].scroll_child, None);
        assert_eq!(off_entries[0].label.as_ref(), "音量增益放大 (最高 200%)");
        assert_eq!(off_entries[1].action, PopoverAction::SelectAudioTrack(1));
        assert_eq!(off_entries[1].scroll_child, Some(0));
        assert_eq!(off_entries[2].scroll_child, Some(3));
        assert!(matches!(
            off_model.leading_fixed[0].row,
            AudioAction::VolumeBoost { enabled: false }
        ));

        let on_model = build_audio_model_from_parts(UiLocale::En, true, &[], &devices, "auto");
        let on_entries = on_model.entries();
        assert_eq!(on_entries.len(), 2);
        assert_eq!(on_entries[0].action, PopoverAction::ToggleVolumeBoost);
        assert_eq!(on_entries[0].label.as_ref(), "Volume Boost (up to 200%)");
        assert!(matches!(
            on_model.leading_fixed[0].row,
            AudioAction::VolumeBoost { enabled: true }
        ));

        let pct = format!("{:.0}%", BOOST_MAX_VOLUME);
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            assert!(audio_volume_boost_label(loc).contains(&pct));
            assert!(settings_media::volume_boost_copy(loc).0.contains(&pct));
        }
    }
}
