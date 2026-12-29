//! Subtitle track & delay popover (`kit::form::stepper`) and audio track /
//! output device selection popover, driven by a single [`PopoverModel`] source of truth.

use gpui::{
    AnyElement, App, Context, ElementId, Entity, InteractiveElement, IntoElement, MouseButton,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, div, px,
};
use iris_app::UiLocale;
use iris_app::playback::{audio_eq_preset_label, format_audio_delay, format_sub_delay};
use iris_core::player::{AudioDevice, SubtitleSlot, Track, TrackKind};
use iris_core::settings::{
    AudioEqPreset, DEFAULT_SECONDARY_SUB_GAP, DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_POS,
    DEFAULT_SUB_SCALE, MAX_AUDIO_DELAY, MAX_SECONDARY_SUB_GAP, MAX_SUB_DELAY, MAX_SUB_POS,
    MAX_SUB_SCALE, MIN_SECONDARY_SUB_GAP, MIN_SUB_POS, MIN_SUB_SCALE,
};

use super::super::WindowShell;
use super::super::kit::form::{StepAvailability, chip_button, segmented, stepper_for, toggle};
use super::super::kit::list_row::{select_row, with_kb_focus_ring};
use super::super::kit::{hbetween, stable_element_id, text_label, tip, vstack};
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
    hbetween(TRACK_ADJ_GAP)
        .py(px(TRACK_ADJ_PAD_Y))
        .flex_none()
        .px(px(POPOVER_ROW_PAD_X))
        .flex_wrap()
        .border_b_1()
        .border_color(t.line)
        .child(
            text_label(label, t.text_sm, t.text_dim)
                .flex_none()
                .whitespace_nowrap(),
        )
}

pub(super) enum SubStatic {
    Header { slot: SubtitleSlot },
    Empty,
    SecondaryPosition,
}

pub(super) enum AudioStatic {
    EmptyTracks,
    ChannelsAndEq,
    OutputDeviceHeader,
}

pub(super) struct TrackRow {
    id: ElementId,
    active: bool,
}

fn track_choice<S>(
    target: impl std::hash::Hash,
    label: impl Into<SharedString>,
    action: PopoverAction,
    active: bool,
) -> ScrollNode<S, TrackRow> {
    // GPUI keeps a pending press by ID across renders. A replacement device or
    // track in the same slot must never inherit that press.
    let label = label.into();
    let id = stable_element_id(
        "track-choice",
        (std::mem::discriminant(&action), target, &label),
    );
    ScrollNode::Action {
        label,
        action,
        row: TrackRow { id, active },
    }
}

fn audio_volume_boost_label(loc: UiLocale) -> &'static str {
    loc.pick("音量增益放大 (最高 200%)", "Volume Boost (up to 200%)")
}

pub(super) fn build_sub_model(m: &WindowShell) -> PopoverModel<SubStatic, TrackRow> {
    let loc = m.ui_locale();
    let generation = m.playback().committed_generation();
    let session = m.playback_view();
    let state = session.state();
    let tracks = session.tracks_of(TrackKind::Sub);
    let primary_visible = tracks.iter().any(|tr| tr.selected) && state.subs_visible;
    let secondary_id = state.secondary_sub.parse::<i64>().ok();
    let secondary_visible = secondary_id.is_some() && state.secondary_subs_visible;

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
        scroll_nodes.push(track_choice(
            (generation, slot as u8),
            clear_label,
            PopoverAction::ClearSubtitleSlot(slot),
            !visible,
        ));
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
                scroll_nodes.push(track_choice(
                    (generation, id),
                    super::super::strings::chrome::track_label(loc, tr),
                    action,
                    active,
                ));
            }
        }
        scroll_nodes.push(track_choice(
            (generation, slot as u8),
            load_label,
            PopoverAction::LoadExternalSubtitle(slot),
            false,
        ));
        if matches!(slot, SubtitleSlot::Secondary) {
            scroll_nodes.push(ScrollNode::Static(SubStatic::SecondaryPosition));
        }
    }

    PopoverModel::scroll_only(scroll_nodes)
}

pub(super) fn build_audio_model(m: &WindowShell) -> PopoverModel<AudioStatic, TrackRow> {
    let loc = m.ui_locale();
    let tracks = m.playback_view().tracks_of(TrackKind::Audio);
    build_audio_model_from_parts(
        loc,
        m.playback().committed_generation(),
        m.settings().volume_boost,
        &tracks,
        m.playback().audio_devices(),
        &m.settings().audio_device,
    )
}

fn build_audio_model_from_parts(
    loc: UiLocale,
    generation: u64,
    volume_boost: bool,
    tracks: &[&Track],
    audio_devices: &[AudioDevice],
    current_device: &str,
) -> PopoverModel<AudioStatic, TrackRow> {
    let cur_dev = if current_device.trim().is_empty() {
        "auto"
    } else {
        current_device.trim()
    };

    let leading_fixed = vec![FixedAction {
        label: audio_volume_boost_label(loc).into(),
        action: PopoverAction::ToggleVolumeBoost,
        row: TrackRow {
            id: ("audio-vol-boost-row", usize::from(volume_boost)).into(),
            active: volume_boost,
        },
    }];

    let mut scroll_nodes = Vec::new();
    if tracks.is_empty() {
        scroll_nodes.push(ScrollNode::Static(AudioStatic::EmptyTracks));
    } else {
        for tr in tracks {
            scroll_nodes.push(track_choice(
                (generation, tr.id),
                super::super::strings::chrome::track_label(loc, tr),
                PopoverAction::SelectAudioTrack(tr.id),
                tr.selected,
            ));
        }
    }
    scroll_nodes.push(ScrollNode::Static(AudioStatic::ChannelsAndEq));
    scroll_nodes.push(ScrollNode::Static(AudioStatic::OutputDeviceHeader));

    for dev in audio_devices {
        let label = super::super::strings::chrome::audio_device_label(loc, dev, false);
        scroll_nodes.push(track_choice(
            &dev.name,
            label.clone(),
            PopoverAction::SelectAudioDevice {
                name: dev.name.clone(),
                osd_label: label,
            },
            dev.name == cur_dev,
        ));
    }

    PopoverModel {
        leading_fixed,
        scroll_nodes,
        trailing_fixed: Vec::new(),
    }
}

fn render_track_row(
    model: &Entity<WindowShell>,
    item: RenderAction<TrackRow>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let TrackRow { id, active } = item.row;
    let action = item.action;
    let row = if matches!(action, PopoverAction::LoadExternalSubtitle(_)) {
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
                .child(item.label),
            item.kb_focused,
            t,
        )
    } else {
        let row = select_row(id, item.label, None, active, item.kb_focused, false, t, cx);
        if matches!(action, PopoverAction::SelectAudioDevice { .. }) {
            row.text_size(t.text_sm)
        } else {
            row
        }
    };
    row.on_click(model_listener(model, move |this, _, w, cx| {
        this.execute_popover_action(action.clone(), w, cx);
    }))
    .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn pb_track_stepper_row<T: PartialOrd + Copy>(
    model: &Entity<WindowShell>,
    label: &'static str,
    id: &'static str,
    display: String,
    (val, min, max): (T, T, T),
    dirty: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
    on_step: impl Fn(&mut WindowShell, isize, &mut Context<WindowShell>) + Copy + 'static,
    on_reset: impl Fn(&mut WindowShell, &mut Context<WindowShell>) + 'static,
) -> gpui::Div {
    track_adjustment_row(label, t).child(stepper_for(
        id,
        display,
        StepAvailability::between(val, min, max),
        dirty,
        loc,
        t,
        cx,
        model_listener(model, move |this, _, _, cx| {
            on_step(this, -1, cx);
            this.notify_ui(cx);
        }),
        model_listener(model, move |this, _, _, cx| {
            on_step(this, 1, cx);
            this.notify_ui(cx);
        }),
        model_listener(model, move |this, _, _, cx| {
            on_reset(this, cx);
            this.notify_ui(cx);
        }),
    ))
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
        pb_track_stepper_row(
            model,
            loc.pick("时间偏移", "Delay"),
            "sub-delay",
            format_sub_delay(delay),
            (delay, -MAX_SUB_DELAY, MAX_SUB_DELAY),
            delay != 0.,
            loc,
            t,
            cx,
            |this, dir, cx| {
                let out = this.app.playback_mut().adjust_sub_delay(dir as f64 * 0.1);
                this.apply_playback_action(out, cx);
            },
            |this, cx| {
                let out = this.app.playback_mut().reset_sub_delay();
                this.apply_playback_action(out, cx);
            },
        ),
        pb_track_stepper_row(
            model,
            loc.pick("垂直位置", "Position"),
            "sub-pos",
            format!("{sub_pos}%"),
            (sub_pos, MIN_SUB_POS, MAX_SUB_POS),
            sub_pos != DEFAULT_SUB_POS,
            loc,
            t,
            cx,
            |this, dir, cx| {
                let (out, wb) = this.app.step_sub_pos(dir as i64 * 5);
                this.apply_remembered_playback_action(out, wb, cx);
            },
            |this, cx| {
                let (out, wb) = this.app.reset_sub_pos();
                this.apply_remembered_playback_action(out, wb, cx);
            },
        ),
        pb_track_stepper_row(
            model,
            loc.pick("字幕缩放", "Scale"),
            "sub-scale",
            format!("{sub_scale:.2}×"),
            (sub_scale, MIN_SUB_SCALE, MAX_SUB_SCALE),
            sub_scale != DEFAULT_SUB_SCALE,
            loc,
            t,
            cx,
            |this, dir, cx| {
                let wb = this.app.step_sub_scale(dir as f64 * 0.1);
                this.apply_workbench_changes(wb, None, cx);
            },
            |this, cx| {
                let wb = this.app.reset_sub_scale();
                this.apply_workbench_changes(wb, None, cx);
            },
        ),
    ]
}

pub(super) fn render_sub_popover(
    model: &Entity<WindowShell>,
    sub_model: PopoverModel<SubStatic, TrackRow>,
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
    let focused_ix = sub_model.focused_index(m);
    let scroll_handle = m.overlays.menu_scroll.clone();
    let sub_hint = m
        .key_hint("cycle_sub")
        .map(|key| format!("{} {key}", loc.pick("换轨", "Cycle")).into());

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
                    let v = m.settings().secondary_sub_gap;
                    pb_track_stepper_row(
                        model,
                        loc.pick("副字幕间距", "Secondary Gap"),
                        "secondary-sub-gap",
                        format!("{v}%"),
                        (v, MIN_SECONDARY_SUB_GAP, MAX_SECONDARY_SUB_GAP),
                        v != DEFAULT_SECONDARY_SUB_GAP,
                        loc,
                        t,
                        cx,
                        |this, dir, cx| {
                            let (out, wb) = this.app.step_secondary_sub_gap(dir as i64);
                            this.apply_remembered_playback_action(out, wb, cx);
                        },
                        |this, cx| {
                            let (out, wb) = this.app.reset_secondary_sub_gap();
                            this.apply_remembered_playback_action(out, wb, cx);
                        },
                    )
                    .into_any_element()
                } else {
                    let v = m.settings().secondary_sub_pos;
                    pb_track_stepper_row(
                        model,
                        loc.pick("副字幕位置", "Secondary Position"),
                        "secondary-sub-pos",
                        format!("{v}%"),
                        (v, MIN_SUB_POS, MAX_SUB_POS),
                        v != DEFAULT_SECONDARY_SUB_POS,
                        loc,
                        t,
                        cx,
                        |this, dir, cx| {
                            let (out, wb) = this.app.step_secondary_sub_pos(dir as i64 * 5);
                            this.apply_remembered_playback_action(out, wb, cx);
                        },
                        |this, cx| {
                            let (out, wb) = this.app.reset_secondary_sub_pos();
                            this.apply_remembered_playback_action(out, wb, cx);
                        },
                    )
                    .into_any_element()
                }
            }
            RenderScrollNode::Action(item) => render_track_row(model, item, t, cx),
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
    audio_model: PopoverModel<AudioStatic, TrackRow>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let audio_delay = m.playback_view().state().audio_delay;
    let audio_channels = m.settings().audio_channels;
    let audio_eq = m.settings().audio_eq_preset;
    let focused_ix = audio_model.focused_index(m);
    let scroll_handle = m.overlays.menu_scroll.clone();
    let audio_hint = m
        .key_hint("cycle_audio")
        .map(|key| format!("{} {key}", loc.pick("换轨", "Cycle")).into());
    let channel_opts = settings_media::audio_channels_options(loc);

    let parts = audio_model.into_render_parts(focused_ix);
    let (_, boost_hint) = settings_media::volume_boost_copy(loc);

    let volume_boost_row = parts.leading.into_iter().next().map(|item| {
        let enabled = item.row.active;
        with_kb_focus_ring(
            div()
                .id(item.row.id)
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
                .on_click(model_listener(model, move |this, _, _, cx| {
                    this.set_volume_boost(!enabled, cx);
                }))
                .child(
                    text_label(
                        item.label,
                        t.text_sm,
                        if enabled { t.text } else { t.text_dim },
                    )
                    .flex_none()
                    .whitespace_nowrap(),
                )
                .child(toggle(
                    "pop-vol-boost",
                    enabled,
                    t,
                    None,
                    model_listener(model, |this, &next, _, cx| {
                        this.set_volume_boost(next, cx);
                    }),
                )),
            item.kb_focused,
            t,
        )
    });

    let scroll_children: Vec<AnyElement> = parts
        .scroll
        .into_iter()
        .map(|node| match node {
            RenderScrollNode::Action(item) => render_track_row(model, item, t, cx),
            RenderScrollNode::Static(AudioStatic::EmptyTracks) => div()
                .w_full()
                .flex_none()
                .px(px(POPOVER_ROW_PAD_X))
                .py(px(SPACE_SM))
                .text_size(t.text_sm)
                .text_color(t.text_faint)
                .child(loc.pick("当前媒体没有音轨", "No audio tracks in current media"))
                .into_any_element(),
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
                        vstack(AUDIO_GROUP_GAP)
                            .w_full()
                            .child(text_label(
                                loc.pick("声道输出", "Channels"),
                                t.text_xs,
                                t.text_dim,
                            ))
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
                        vstack(AUDIO_GROUP_GAP)
                            .child(text_label(
                                loc.pick("音效预设", "Audio EQ"),
                                t.text_xs,
                                t.text_dim,
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(SPACE_XS))
                                    .children(audio_eq_chips),
                            ),
                    )
                    .into_any_element()
            }
            RenderScrollNode::Static(AudioStatic::OutputDeviceHeader) => div()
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
        .child(pb_track_stepper_row(
            model,
            loc.pick("音画同步", "A/V Sync"),
            "audio-delay",
            format_audio_delay(audio_delay),
            (audio_delay, -MAX_AUDIO_DELAY, MAX_AUDIO_DELAY),
            audio_delay != 0.,
            loc,
            t,
            cx,
            |this, dir, cx| {
                let out = this
                    .app
                    .playback_mut()
                    .adjust_audio_delay(dir as f64 * 0.05);
                this.apply_playback_action(out, cx);
            },
            |this, cx| {
                let out = this.app.playback_mut().reset_audio_delay();
                this.apply_playback_action(out, cx);
            },
        ))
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
        PopoverAction, RenderScrollNode, audio_volume_boost_label, build_audio_model_from_parts,
        settings_media,
    };

    #[test]
    fn audio_device_press_follows_the_device_across_hotplug() {
        let device = |name: &str| AudioDevice {
            name: name.into(),
            description: "Speakers".into(),
        };
        let device_ids = |devices: &[AudioDevice]| {
            build_audio_model_from_parts(UiLocale::En, 1, false, &[], devices, "auto")
                .into_render_parts(None)
                .scroll
                .into_iter()
                .filter_map(|node| {
                    let RenderScrollNode::Action(item) = node else {
                        return None;
                    };
                    matches!(item.action, PopoverAction::SelectAudioDevice { .. })
                        .then_some(item.row.id)
                })
                .collect::<Vec<_>>()
        };
        let before = device_ids(&[device("usb"), device("hdmi")]);
        let after = device_ids(&[device("hdmi")]);
        assert_ne!(before[0], after[0], "HDMI inherited the USB press");
        assert_eq!(before[1], after[0], "HDMI changed identity when USB left");
        let renamed = device_ids(&[AudioDevice {
            description: "Headphones".into(),
            ..device("hdmi")
        }]);
        assert_ne!(after[0], renamed[0]);
    }

    fn audio_track() -> Track {
        Track {
            id: 1,
            kind: TrackKind::Audio,
            title: "English".into(),
            lang: "en".into(),
            codec: "aac".into(),
            selected: true,
            external: false,
            external_path: None,
            is_text_codec: false,
        }
    }

    #[test]
    fn track_press_expires_on_new_media_or_changed_track_but_not_selection() {
        let row_id = |generation, track: &Track| {
            let model = build_audio_model_from_parts(
                UiLocale::En,
                generation,
                false,
                &[track],
                &[],
                "auto",
            );
            let RenderScrollNode::Action(row) = model.into_render_parts(None).scroll.remove(0)
            else {
                panic!("expected an audio track");
            };
            row.row.id
        };
        let mut track = audio_track();
        let press = row_id(1, &track);
        track.selected = false;
        assert_eq!(press, row_id(1, &track));
        assert_ne!(press, row_id(2, &track));
        track.title = "Director commentary".into();
        assert_ne!(press, row_id(1, &track));
        track.title = "English".into();
        track.id += 1;
        assert_ne!(press, row_id(1, &track));
    }

    #[test]
    fn audio_popover_surfaces_volume_boost_toggle_at_leading_fixed_slot() {
        let track = audio_track();
        let devices = vec![AudioDevice {
            name: "auto".into(),
            description: "Auto".into(),
        }];

        let off_model =
            build_audio_model_from_parts(UiLocale::ZhHans, 1, false, &[&track], &devices, "auto");
        let off_entries = off_model.entries();
        assert_eq!(off_entries.len(), 3);
        assert_eq!(off_entries[0].action, PopoverAction::ToggleVolumeBoost);
        assert_eq!(off_entries[0].scroll_child, None);
        assert_eq!(off_entries[0].label.as_ref(), "音量增益放大 (最高 200%)");
        assert_eq!(off_entries[1].action, PopoverAction::SelectAudioTrack(1));
        assert_eq!(off_entries[1].scroll_child, Some(0));
        assert_eq!(off_entries[2].scroll_child, Some(3));
        assert!(!off_model.leading_fixed[0].row.active);

        let on_model = build_audio_model_from_parts(UiLocale::En, 1, true, &[], &devices, "auto");
        let on_entries = on_model.entries();
        assert_eq!(on_entries.len(), 2);
        assert_eq!(on_entries[0].action, PopoverAction::ToggleVolumeBoost);
        assert_eq!(on_entries[0].label.as_ref(), "Volume Boost (up to 200%)");
        assert!(on_model.leading_fixed[0].row.active);

        let pct = format!("{:.0}%", BOOST_MAX_VOLUME);
        for loc in [UiLocale::ZhHans, UiLocale::En] {
            assert!(audio_volume_boost_label(loc).contains(&pct));
            assert!(settings_media::volume_boost_copy(loc).0.contains(&pct));
        }
    }
}
