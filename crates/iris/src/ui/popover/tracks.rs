//! Subtitle track & delay popover (`kit::form::stepper`) and audio track /
//! output device selection popover, unified on `kit::list_row::select_row`.

use gpui::{
    App, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    StatefulInteractiveElement, Styled, div, prelude::FluentBuilder, px,
};
use iris_app::UiLocale;
use iris_app::playback::{audio_channels_label_for, audio_eq_preset_label_for};
use iris_core::player::TrackKind;
use iris_core::settings::{AudioChannelsMode, AudioEqPreset, DEFAULT_SUB_POS, DEFAULT_SUB_SCALE};

use super::super::WindowShell;
use super::super::kit::form::{chip_button, segmented, stepper_for};
use super::super::kit::list_row::{select_row, with_kb_focus_ring};
use super::super::kit::tip;
use super::super::views::model_listener;
use super::popover_header;
use crate::theme::ThemeTokens;

fn audio_channels_options(loc: UiLocale) -> [(&'static str, AudioChannelsMode); 3] {
    [
        (
            audio_channels_label_for(loc, AudioChannelsMode::AutoSafe),
            AudioChannelsMode::AutoSafe,
        ),
        (
            audio_channels_label_for(loc, AudioChannelsMode::Stereo),
            AudioChannelsMode::Stereo,
        ),
        (
            audio_channels_label_for(loc, AudioChannelsMode::Mono),
            AudioChannelsMode::Mono,
        ),
    ]
}

pub(super) fn render_sub_popover(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let visible = state.subs_visible;
    let delay = state.sub_delay;
    let sub_pos = state.sub_pos;
    let sub_scale = m.settings().sub_scale;
    let secondary_id = state.secondary_sub.parse::<i64>().ok();
    let secondary_visible = state.secondary_subs_visible;
    let tracks = session.tracks_of(TrackKind::Sub);
    let track_count = tracks.len();
    let has_tracks = track_count > 0;
    let focused_ix = m.overlays.popover_index;
    let scroll_handle = m.overlays.menu_scroll.clone();
    let sub_hint = m.key_hint("cycle_sub");

    let rows = tracks.into_iter().enumerate().map(|(ix, tr)| {
        let active = visible && tr.selected;
        let kb_focused = focused_ix == Some(ix + 1);
        let id = tr.id;
        let is_secondary = secondary_visible && secondary_id == Some(id);
        let label = super::super::strings::chrome::track_label(loc, tr);
        div()
            .w_full()
            .flex()
            .items_center()
            .pr(px(6.))
            .gap(px(4.))
            .child(
                div().flex_1().min_w(px(0.)).child(
                    select_row(
                        ("sub-track", id as usize),
                        label,
                        None,
                        active,
                        kb_focused,
                        false,
                        t,
                        cx,
                    )
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        let out = this.app.playback_mut().select_subtitle(id);
                        this.overlays.popover = None;
                        this.apply_playback_action(out, cx);
                        this.notify_ui(cx);
                    })),
                ),
            )
            .child(
                div()
                    .id(("sub-sec", id as usize))
                    .flex_none()
                    .h(px(20.))
                    .px(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(t.radius_sm)
                    .border_1()
                    .border_color(if is_secondary { t.accent } else { t.line })
                    .bg(if is_secondary {
                        t.selected
                    } else {
                        t.window_bg
                    })
                    .cursor_pointer()
                    .whitespace_nowrap()
                    .text_size(t.text_xs)
                    .text_color(if is_secondary { t.accent } else { t.text_dim })
                    .hover(|s| s.bg(t.hover).text_color(t.text))
                    .tooltip(tip(
                        if is_secondary {
                            loc.pick("取消双语副字幕显示", "Hide secondary subtitle track")
                        } else {
                            loc.pick(
                                "设为双语副字幕（顶部同时显示）",
                                "Show as secondary subtitle (dual subtitles)",
                            )
                        },
                        None,
                    ))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        let target = if is_secondary { None } else { Some(id) };
                        let out = this.app.playback_mut().select_secondary_subtitle(target);
                        this.apply_playback_action(out, cx);
                        this.notify_ui(cx);
                    }))
                    .child(loc.pick("副", "2nd")),
            )
    });

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("字幕轨道", "Subtitles"),
            sub_hint,
            t,
            cx,
        ))
        .child(
            select_row(
                "sub-toggle-row",
                if visible {
                    loc.pick("隐藏字幕", "Hide Subtitles")
                } else {
                    loc.pick("字幕已关闭", "Subtitles Off")
                },
                None,
                !visible,
                focused_ix == Some(0),
                false,
                t,
                cx,
            )
            .border_b_1()
            .border_color(t.line)
            .on_click(model_listener(model, |this, _, _, cx| {
                let out = this.app.playback_mut().toggle_subtitles();
                this.apply_playback_action(out, cx);
                this.overlays.popover = None;
                this.notify_ui(cx);
            })),
        )
        .child(
            div()
                .py(px(6.))
                .flex_none()
                .px(px(10.))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("时间偏移", "Delay")),
                )
                .child(stepper_for(
                    "sub-delay",
                    format!("{delay:+.1}s"),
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
        )
        .child(
            div()
                .py(px(6.))
                .flex_none()
                .px(px(10.))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("垂直位置", "Position")),
                )
                .child(stepper_for(
                    "sub-pos",
                    format!("{sub_pos}%"),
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
        )
        .child(
            div()
                .py(px(6.))
                .flex_none()
                .px(px(10.))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("字幕缩放", "Scale")),
                )
                .child(stepper_for(
                    "sub-scale",
                    format!("{sub_scale:.2}×"),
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
        )
        .child(
            div()
                .id("sub-list")
                .flex_1()
                .min_h(px(0.))
                .max_h(px(180.))
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .py(px(4.))
                .flex()
                .flex_col()
                .children(rows)
                .when(!has_tracks, |d| {
                    d.child(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(loc.pick(
                                "无内嵌字幕 · 拖入或点击下方按钮加载外挂字幕",
                                "No embedded subtitles · drop a file or load external below",
                            )),
                    )
                }),
        )
        .child(with_kb_focus_ring(
            div()
                .id("sub-load-external")
                .flex_none()
                .h(t.row_h)
                .px(px(10.))
                .flex()
                .items_center()
                .border_t_1()
                .border_color(t.line)
                .cursor_pointer()
                .text_size(t.text_sm)
                .text_color(t.accent)
                .hover(|s| s.bg(t.hover))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.overlays.popover = None;
                    this.notify_ui(cx);
                    this.prompt_load_subtitles(cx);
                }))
                .child(loc.pick("+ 加载外挂字幕…", "+ Load External Subtitle…")),
            focused_ix == Some(track_count + 1),
            t,
        ))
}

pub(super) fn render_audio_popover(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let audio_delay = session.state().audio_delay;
    let audio_channels = m.settings().audio_channels;
    let audio_eq = m.settings().audio_eq_preset;
    let tracks = session.tracks_of(TrackKind::Audio);
    let track_count = tracks.len();
    let has_tracks = track_count > 0;
    let focused_ix = m.overlays.popover_index;
    let scroll_handle = m.overlays.menu_scroll.clone();
    let audio_hint = m.key_hint("cycle_audio");

    let track_rows = tracks.into_iter().enumerate().map(|(ix, tr)| {
        let active = tr.selected;
        let kb_focused = focused_ix == Some(ix);
        let id = tr.id;
        let label = super::super::strings::chrome::track_label(loc, tr);
        select_row(
            ("audio-track", id as usize),
            label,
            None,
            active,
            kb_focused,
            false,
            t,
            cx,
        )
        .on_click(model_listener(model, move |this, _, _, cx| {
            let out = this.app.playback_mut().select_audio(id);
            this.overlays.popover = None;
            this.apply_playback_action(out, cx);
            this.notify_ui(cx);
        }))
    });

    let audio_eq_chips = AudioEqPreset::ALL
        .into_iter()
        .enumerate()
        .map(|(i, preset)| {
            let active = audio_eq == preset;
            chip_button(
                ("audio-eq", i),
                audio_eq_preset_label_for(loc, preset),
                active,
                t,
            )
            .px(px(6.))
            .text_size(t.text_xs)
            .on_click(model_listener(model, move |this, _, _, cx| {
                let (out, wb) = this.app.set_audio_eq_preset(preset);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
            }))
        });

    let cur_dev = if m.settings().audio_device.trim().is_empty() {
        "auto"
    } else {
        m.settings().audio_device.trim()
    };
    let device_rows = m
        .playback()
        .audio_devices()
        .iter()
        .cloned()
        .enumerate()
        .map(|(i, dev)| {
            let active = dev.name == cur_dev;
            let kb_focused = focused_ix == Some(track_count + i);
            let dev_name = dev.name.clone();
            let dev_label = super::super::strings::chrome::audio_device_label(loc, &dev, false);
            let osd_label = dev_label.clone();
            select_row(
                ("audio-dev", i),
                dev_label,
                None,
                active,
                kb_focused,
                false,
                t,
                cx,
            )
            .text_size(t.text_sm)
            .on_click(model_listener(model, move |this, _, _, cx| {
                let loc = this.ui_locale();
                let (playback_out, wb) = this.app.set_audio_device(dev_name.clone());
                this.apply_playback_action(playback_out, cx);
                this.overlays.popover = None;
                this.show_osd(
                    format!("{} · {osd_label}", loc.pick("音频输出", "Audio Output")),
                    cx,
                );
                this.apply_workbench_changes(wb, None, cx);
                this.notify_ui(cx);
            }))
        });

    let channel_opts = audio_channels_options(loc);

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("音轨", "Audio Tracks"),
            audio_hint,
            t,
            cx,
        ))
        .child(
            div()
                .py(px(6.))
                .flex_none()
                .px(px(10.))
                .flex()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(6.))
                .border_b_1()
                .border_color(t.line)
                .child(
                    div()
                        .flex_none()
                        .whitespace_nowrap()
                        .text_size(t.text_sm)
                        .text_color(t.text_dim)
                        .child(loc.pick("音画同步", "A/V Sync")),
                )
                .child(stepper_for(
                    "audio-delay",
                    format!("{audio_delay:+.2}s"),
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
                .min_h(px(0.))
                .overflow_y_scroll()
                .track_scroll(&scroll_handle)
                .py(px(4.))
                .flex()
                .flex_col()
                .children(track_rows)
                .when(!has_tracks, |d| {
                    d.child(
                        div()
                            .px(px(10.))
                            .py(px(8.))
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(
                                loc.pick("当前媒体没有音轨", "No audio tracks in current media"),
                            ),
                    )
                })
                .child(
                    div()
                        .mt(px(4.))
                        .border_t_1()
                        .border_color(t.line)
                        .px(px(10.))
                        .py(px(8.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(5.))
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
                                .gap(px(5.))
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
                                        .gap(px(4.))
                                        .children(audio_eq_chips),
                                ),
                        ),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_color(t.line)
                        .min_h(t.control_h_sm)
                        .px(px(10.))
                        .flex()
                        .items_center()
                        .text_size(t.text_xs)
                        .text_color(t.text_dim)
                        .child(loc.pick("音频输出设备", "Output Device")),
                )
                .children(device_rows),
        )
}
