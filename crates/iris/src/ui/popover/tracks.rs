//! Subtitle and audio panels: pick a track first, tune it under "More options".

use iris_app::UiLocale;
use iris_app::playback::{format_audio_delay, format_sub_delay};
use iris_core::player::{AudioDevice, SubtitleSlot, Track, TrackKind};
use iris_core::settings::{
    AssOverride, AudioChannelsMode, AudioEqPreset, DEFAULT_SECONDARY_SUB_GAP,
    DEFAULT_SECONDARY_SUB_POS, DEFAULT_SUB_POS, DEFAULT_SUB_SCALE, MAX_AUDIO_DELAY,
    MAX_SECONDARY_SUB_GAP, MAX_SUB_DELAY, MAX_SUB_POS, MAX_SUB_SCALE, MIN_SECONDARY_SUB_GAP,
    MIN_SUB_POS, MIN_SUB_SCALE,
};

use super::more::more_options_row;
use super::{INDENT, MenuNode, PopoverAction, PopoverSection};
use crate::assets::Icon;
use crate::ui::WindowShell;
use crate::ui::strings::chrome::{audio_device_label, track_detail, track_name};
use crate::ui::strings::settings::media::{audio_channels_options, audio_eq_options};

fn track_node(
    loc: UiLocale,
    prefix: &str,
    track: &Track,
    selected: bool,
    indent: f32,
    action: PopoverAction,
) -> MenuNode {
    MenuNode::choice(
        format!("{prefix}:{}", track.id),
        track_name(loc, track),
        Some(track_detail(loc, track).into()),
        selected,
        indent,
        action,
    )
}

pub(super) fn subtitle_nodes(m: &WindowShell) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let tracks = session.tracks_of(TrackKind::Sub);
    let load = |slot| {
        MenuNode::action(
            match slot {
                SubtitleSlot::Primary => "sub-load",
                SubtitleSlot::Secondary => "sub-load-second",
            },
            Icon::Plus,
            loc.pick("载入字幕文件", "Load Subtitle File"),
            match slot {
                SubtitleSlot::Primary => m.key_hint("load_subtitle"),
                SubtitleSlot::Secondary => None,
            },
            PopoverAction::LoadExternalSubtitle(slot),
        )
    };
    if tracks.is_empty() {
        return vec![
            MenuNode::note(if session.kind() == Some(iris_core::library::Kind::Audio) {
                loc.pick("没有歌词轨道", "No lyrics tracks")
            } else {
                loc.pick("这个视频没有字幕", "This video has no subtitles")
            }),
            load(SubtitleSlot::Primary),
        ];
    }

    let primary = tracks
        .iter()
        .find(|track| track.selected && state.subs_visible)
        .copied();
    let second_id = state
        .secondary_sub
        .parse::<i64>()
        .ok()
        .filter(|_| state.secondary_subs_visible);
    let mut nodes = vec![MenuNode::choice(
        "sub-off",
        loc.pick("关闭", "Off"),
        None,
        primary.is_none(),
        0.,
        PopoverAction::ClearSubtitleSlot(SubtitleSlot::Primary),
    )];
    nodes.extend(tracks.iter().map(|track| {
        track_node(
            loc,
            "sub",
            track,
            primary.is_some_and(|primary| primary.id == track.id),
            0.,
            PopoverAction::SelectSubtitle(track.id),
        )
    }));
    nodes.push(load(SubtitleSlot::Primary));
    nodes.push(MenuNode::divider());

    let open = m
        .overlays
        .popover_view
        .is_open(PopoverSection::SecondSubtitle);
    let second = tracks.iter().find(|track| Some(track.id) == second_id);
    nodes.push(MenuNode::value(
        "sub-second",
        None,
        loc.pick("第二字幕", "Second Subtitles"),
        second.map_or_else(
            || loc.pick("关闭", "Off").to_owned(),
            |track| track_name(loc, track),
        ),
        Some(open),
        PopoverAction::ToggleSection(PopoverSection::SecondSubtitle),
    ));
    if open {
        nodes.push(MenuNode::choice(
            "sub-second-off",
            loc.pick("关闭", "Off"),
            None,
            second.is_none(),
            INDENT,
            PopoverAction::ClearSubtitleSlot(SubtitleSlot::Secondary),
        ));
        // The same line twice helps nobody, so the main track is not offered here.
        nodes.extend(
            tracks
                .iter()
                .filter(|track| primary.is_none_or(|primary| primary.id != track.id))
                .map(|track| {
                    track_node(
                        loc,
                        "sub-second",
                        track,
                        second_id == Some(track.id),
                        INDENT,
                        PopoverAction::SelectSecondarySubtitle(track.id),
                    )
                }),
        );
        nodes.push(load(SubtitleSlot::Secondary));
    }
    let delay = state.sub_delay;
    nodes.push(MenuNode::stepper(
        "sub-delay",
        loc.pick("时间偏移", "Delay"),
        format_sub_delay(delay),
        (delay, -MAX_SUB_DELAY, MAX_SUB_DELAY),
        delay != 0.,
        loc,
        |this, direction, cx| {
            let out = this
                .app
                .playback_mut()
                .adjust_sub_delay(direction as f64 * 0.1);
            this.apply_playback_action(out, cx);
        },
        |this, cx| {
            let out = this.app.playback_mut().reset_sub_delay();
            this.apply_playback_action(out, cx);
        },
    ));
    nodes.extend(subtitle_options(
        loc,
        m.settings(),
        primary,
        second.map(|track| track.id),
        m.overlays.popover_view.is_open(PopoverSection::MoreOptions),
    ));
    nodes
}

/// Why size and position cannot be changed for this track, if they cannot.
fn fixed_style_reason(
    loc: UiLocale,
    track: &Track,
    ass_override: AssOverride,
    follow: bool,
) -> Option<&'static str> {
    if !track.is_text_codec {
        return Some(loc.pick("图片字幕不能调", "Picture subtitles have a fixed size"));
    }
    let styled = matches!(track.codec.to_ascii_lowercase().as_str(), "ass" | "ssa");
    // Stacking enables ASS scaling for the live session (AppModel::session_settings).
    (styled && ass_override == AssOverride::No && !follow).then(|| {
        loc.pick(
            "自带样式的字幕，要先在设置里允许调整",
            "Allow changes to styled subtitles in Settings first",
        )
    })
}

fn subtitle_options(
    loc: UiLocale,
    s: &iris_core::settings::Settings,
    primary: Option<&Track>,
    secondary_id: Option<i64>,
    open: bool,
) -> Vec<MenuNode> {
    let second = secondary_id.is_some();
    let (size, position) = (s.sub_scale, s.sub_pos);
    let (follow, gap, second_position) = (
        s.secondary_sub_follow_primary,
        s.secondary_sub_gap,
        s.secondary_sub_pos,
    );
    let changed = [
        size != DEFAULT_SUB_SCALE,
        position != DEFAULT_SUB_POS,
        second && follow,
        second && follow && gap != DEFAULT_SECONDARY_SUB_GAP,
        second && !follow && second_position != DEFAULT_SECONDARY_SUB_POS,
    ];
    let changed = changed.into_iter().filter(|changed| *changed).count();
    let mut nodes = Vec::from(more_options_row(loc, changed, open));
    if !open {
        return nodes;
    }
    if let Some(reason) =
        primary.and_then(|track| fixed_style_reason(loc, track, s.sub_ass_override, follow))
    {
        nodes.push(MenuNode::note(reason));
    } else {
        nodes.push(MenuNode::stepper(
            "sub-scale",
            loc.pick("大小", "Size"),
            format!("{:.0}%", size * 100.),
            (size, MIN_SUB_SCALE, MAX_SUB_SCALE),
            size != DEFAULT_SUB_SCALE,
            loc,
            |this, direction, cx| {
                let wb = this.app.step_sub_scale(direction as f64 * 0.1);
                this.apply_workbench_changes(wb, None, cx);
            },
            |this, cx| {
                let wb = this.app.reset_sub_scale();
                this.apply_workbench_changes(wb, None, cx);
            },
        ));
        nodes.push(MenuNode::stepper(
            "sub-pos",
            loc.pick("位置", "Position"),
            format!("{position}%"),
            (position, MIN_SUB_POS, MAX_SUB_POS),
            position != DEFAULT_SUB_POS,
            loc,
            |this, direction, cx| {
                let (out, wb) = this.app.step_sub_pos(direction as i64 * 5);
                this.apply_remembered_playback_action(out, wb, cx);
            },
            |this, cx| {
                let (out, wb) = this.app.reset_sub_pos();
                this.apply_remembered_playback_action(out, wb, cx);
            },
        ));
    }
    if let Some(id) = secondary_id {
        nodes.push(MenuNode::switch(
            "sub-second-follow",
            loc.pick(
                "第二字幕跟着主字幕",
                "Second Subtitles Follow the Main Ones",
            ),
            None,
            follow,
            PopoverAction::ToggleSecondaryFollow(id),
        ));
        nodes.push(if follow {
            MenuNode::stepper(
                "sub-second-gap",
                loc.pick("两条字幕的间距", "Gap Between Them"),
                format!("{gap}%"),
                (gap, MIN_SECONDARY_SUB_GAP, MAX_SECONDARY_SUB_GAP),
                gap != DEFAULT_SECONDARY_SUB_GAP,
                loc,
                |this, direction, cx| {
                    let (out, wb) = this.app.step_secondary_sub_gap(direction as i64);
                    this.apply_remembered_playback_action(out, wb, cx);
                },
                |this, cx| {
                    let (out, wb) = this.app.reset_secondary_sub_gap();
                    this.apply_remembered_playback_action(out, wb, cx);
                },
            )
        } else {
            MenuNode::stepper(
                "sub-second-pos",
                loc.pick("第二字幕位置", "Second Subtitle Position"),
                format!("{second_position}%"),
                (second_position, MIN_SUB_POS, MAX_SUB_POS),
                second_position != DEFAULT_SECONDARY_SUB_POS,
                loc,
                |this, direction, cx| {
                    let (out, wb) = this.app.step_secondary_sub_pos(direction as i64 * 5);
                    this.apply_remembered_playback_action(out, wb, cx);
                },
                |this, cx| {
                    let (out, wb) = this.app.reset_secondary_sub_pos();
                    this.apply_remembered_playback_action(out, wb, cx);
                },
            )
        });
    }
    nodes
}

pub(super) fn audio_nodes(m: &WindowShell) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let tracks = session.tracks_of(TrackKind::Audio);
    let mut nodes = if tracks.is_empty() {
        vec![MenuNode::note(loc.pick("没有音轨", "No audio tracks"))]
    } else {
        tracks
            .iter()
            .map(|track| {
                track_node(
                    loc,
                    "audio",
                    track,
                    track.selected,
                    0.,
                    PopoverAction::SelectAudioTrack(track.id),
                )
            })
            .collect()
    };
    nodes.push(MenuNode::divider());
    nodes.extend(device_nodes(
        loc,
        m.playback().audio_devices(),
        &m.settings().audio_device,
        m.overlays
            .popover_view
            .is_open(PopoverSection::OutputDevice),
    ));

    let s = m.settings();
    let delay = session.state().audio_delay;
    let changed = [
        delay != 0.,
        s.volume_boost,
        s.audio_channels != AudioChannelsMode::default(),
        s.audio_eq_preset != AudioEqPreset::default(),
    ];
    let changed = changed.into_iter().filter(|changed| *changed).count();
    let open = m.overlays.popover_view.is_open(PopoverSection::MoreOptions);
    nodes.extend(more_options_row(loc, changed, open));
    if !open {
        return nodes;
    }
    nodes.extend([
        MenuNode::stepper(
            "audio-delay",
            loc.pick("音画同步", "Audio Sync"),
            format_audio_delay(delay),
            (delay, -MAX_AUDIO_DELAY, MAX_AUDIO_DELAY),
            delay != 0.,
            loc,
            |this, direction, cx| {
                let out = this
                    .app
                    .playback_mut()
                    .adjust_audio_delay(direction as f64 * 0.05);
                this.apply_playback_action(out, cx);
            },
            |this, cx| {
                let out = this.app.playback_mut().reset_audio_delay();
                this.apply_playback_action(out, cx);
            },
        ),
        MenuNode::switch(
            "audio-boost",
            loc.pick("音量可调到 200%", "Allow Volume up to 200%"),
            Some(loc.pick("声音可能失真", "Sound may distort").into()),
            s.volume_boost,
            PopoverAction::ToggleVolumeBoost,
        ),
        MenuNode::segments(
            "audio-channels",
            loc.pick("声道", "Channels"),
            audio_channels_options(loc).to_vec(),
            s.audio_channels,
            None,
            |this, value, cx| {
                let (out, wb) = this.app.set_audio_channels(value);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
            },
        ),
        MenuNode::segments(
            "audio-eq",
            loc.pick("音效", "Sound"),
            audio_eq_options(loc).to_vec(),
            s.audio_eq_preset,
            None,
            |this, value, cx| {
                let (out, wb) = this.app.set_audio_eq_preset(value);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
            },
        ),
    ]);
    nodes
}

fn device_nodes(
    loc: UiLocale,
    devices: &[AudioDevice],
    current: &str,
    open: bool,
) -> Vec<MenuNode> {
    let current = match current.trim() {
        "" => "auto",
        name => name,
    };
    let shown = devices.iter().find(|device| device.name == current);
    let mut nodes = vec![MenuNode::value(
        "audio-output",
        None,
        loc.pick("输出设备", "Output Device"),
        shown.map_or_else(
            || {
                if current == "auto" {
                    loc.pick("自动", "Auto").to_owned()
                } else {
                    current.to_owned()
                }
            },
            |device| audio_device_label(loc, device, false),
        ),
        Some(open),
        PopoverAction::ToggleSection(PopoverSection::OutputDevice),
    )];
    if open {
        // Automatic routing is a player setting, available even without a device list.
        if !devices.iter().any(|device| device.name == "auto") {
            let label = loc.pick("自动", "Auto");
            nodes.push(MenuNode::choice(
                "audio-output:auto",
                label,
                None,
                current == "auto",
                INDENT,
                PopoverAction::SelectAudioDevice {
                    name: "auto".into(),
                    osd_label: label.into(),
                },
            ));
        }
        nodes.extend(devices.iter().map(|device| {
            let label = audio_device_label(loc, device, false);
            MenuNode::choice(
                format!("audio-output:{}", device.name),
                label.clone(),
                None,
                device.name == current,
                INDENT,
                PopoverAction::SelectAudioDevice {
                    name: device.name.clone(),
                    osd_label: label,
                },
            )
        }));
    }
    nodes
}

#[cfg(test)]
mod tests {
    use iris_app::UiLocale;
    use iris_core::player::{AudioDevice, Track};
    use iris_core::settings::AssOverride;

    use super::{device_nodes, fixed_style_reason};
    use crate::ui::popover::{PopoverAction, PopoverModel};

    #[test]
    fn devices_with_the_same_label_stay_separate_and_hide_until_opened() {
        let device = |name: &str| AudioDevice {
            name: name.into(),
            description: "Speakers".into(),
        };
        let devices = [device("a"), device("b")];
        let nodes = |open| PopoverModel(device_nodes(UiLocale::En, &devices, "b", open));
        assert_eq!(nodes(false).entry_count(), 1);
        let open = nodes(true);
        assert_eq!(open.entry_count(), 4);
        let names: Vec<_> = (1..4)
            .map(|ix| match open.entry_at(ix).unwrap().action {
                PopoverAction::SelectAudioDevice { name, .. } => name,
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(names, ["auto", "a", "b"]);
    }

    #[test]
    fn secondary_lock_only_targets_the_visible_second_track_in_more_options() {
        let settings = iris_core::settings::Settings::default();
        let options = |track, open| {
            PopoverModel(super::subtitle_options(
                UiLocale::En,
                &settings,
                None,
                track,
                open,
            ))
        };
        assert_eq!(options(None, true).entry_count(), 1);
        assert_eq!(options(Some(3), false).entry_count(), 1);
        assert_eq!(
            options(Some(3), true).entry_at(1).unwrap().action,
            PopoverAction::ToggleSecondaryFollow(3)
        );
    }

    #[test]
    fn size_and_position_say_why_they_are_locked() {
        let reason = |codec: &str, is_text_codec, mode, follow| {
            let track = Track {
                id: 1,
                kind: iris_core::player::TrackKind::Sub,
                title: String::new(),
                lang: String::new(),
                codec: codec.into(),
                selected: true,
                external: false,
                external_path: None,
                is_text_codec,
            };
            fixed_style_reason(UiLocale::En, &track, mode, follow)
        };
        assert!(reason("subrip", true, AssOverride::No, false).is_none());
        assert!(reason("ASS", true, AssOverride::No, false).is_some());
        assert!(reason("ASS", true, AssOverride::No, true).is_none());
        assert!(reason("ass", true, AssOverride::Force, false).is_none());
        assert!(reason("hdmv_pgs_subtitle", false, AssOverride::Force, false).is_some());
    }
}
