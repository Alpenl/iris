//! Dynamic narrow-window overflow controls and 4-channel video EQ sections for the
//! "More" popover, sharing a single [`ScrollNode<MoreStatic, MoreAction>`] model with keyboard navigation.

use crate::ui::kit::IconSize;
use gpui::{
    AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Window, div, px,
};
use iris_app::playback::video_eq_profile_label;
use iris_app::{EqChannel, UiLocale};
use iris_core::settings::{MAX_VIDEO_EQ, OnEof, VideoEqProfile};

use super::{MoreAction, MoreActionRow, MoreStatic};
use crate::assets::Icon;
use crate::theme::{SPACE_SM, SPACE_XS, ThemeTokens};
use crate::ui::WindowShell;
use crate::ui::actions::ToggleMute;
use crate::ui::controls::{DockOverflowControl, playback_mode_icon};
use crate::ui::kit::form::{StepAvailability, chip_button, stepper_for};
use crate::ui::kit::list_row::with_kb_focus_ring;
use crate::ui::kit::{ellipsis_text, hbetween, hstack, icon, vstack};
use crate::ui::popover::{POPOVER_ROW_PAD_X, PluginStatusRow, PopoverAction, ScrollNode};
use crate::ui::state::PopoverKind;
use crate::ui::strings::settings::media::on_eof_label;
use crate::ui::views::model_listener;

const WRAP_ROW_PAD_Y: f32 = 1.;
const VOL_ROW_PAD_X: f32 = 6.;
const VOL_ROW_PAD_Y: f32 = 3.;
const VOL_LABEL_MIN_W: f32 = 64.;
const EQ_CHIP_PAD_X: f32 = 6.;
const EQ_LABEL_MIN_W: f32 = 72.;

pub(super) fn wrap_row(row: impl IntoElement) -> AnyElement {
    div()
        .w_full()
        .px(px(SPACE_XS))
        .py(px(WRAP_ROW_PAD_Y))
        .child(row)
        .into_any_element()
}

pub(in super::super) fn ab_loop_primary_label(
    loc: UiLocale,
    ab_start: Option<f64>,
    ab_end: Option<f64>,
) -> String {
    match (ab_start, ab_end) {
        (Some(a), Some(b)) => format!(
            "{} · {}–{}",
            loc.pick("清除 A-B 循环", "Clear A-B Loop"),
            iris_core::player::format_time(a),
            iris_core::player::format_time(b),
        ),
        (Some(a), None) => format!(
            "{} · A {}",
            loc.pick("设置 A-B 终点 (B)", "Set A-B Point B"),
            iris_core::player::format_time(a),
        ),
        _ => loc.pick("设置 A-B 起点 (A)", "Set A-B Point A").to_string(),
    }
}

pub(super) fn build_overflow_nodes(
    m: &WindowShell,
    overflow: &[DockOverflowControl],
    window: &Window,
) -> Vec<ScrollNode<MoreStatic, MoreAction>> {
    if overflow.is_empty() {
        return Vec::new();
    }
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let (hflip, _) = session.display_flips();
    let is_fav = session
        .current_media_uri()
        .is_some_and(|u| m.catalog().store().is_favorite(&u));
    let mut nodes = Vec::with_capacity(overflow.len());

    let push_menu = |nodes: &mut Vec<ScrollNode<MoreStatic, MoreAction>>,
                     id: SharedString,
                     glyph: Option<Icon>,
                     label: SharedString,
                     hint: Option<SharedString>,
                     active: bool,
                     action: PopoverAction| {
        nodes.push(ScrollNode::Action {
            label,
            action,
            row: MoreAction::Action(MoreActionRow {
                id,
                icon: glyph,
                hint,
                active,
                pad_x: 4.,
            }),
        });
    };

    for &ctrl in overflow {
        match ctrl {
            DockOverflowControl::Subtitles => push_menu(
                &mut nodes,
                "ov-subs".into(),
                Some(Icon::Subtitles),
                loc.pick("字幕与时间偏移…", "Subtitles & Delay…").into(),
                m.key_hint("cycle_sub"),
                state.subs_visible,
                PopoverAction::OpenPopover(PopoverKind::Subtitles),
            ),
            DockOverflowControl::AudioTrack => push_menu(
                &mut nodes,
                "ov-audio".into(),
                Some(Icon::Audio),
                loc.pick("音轨与输出设备…", "Audio Tracks & Output…").into(),
                m.key_hint("cycle_audio"),
                false,
                PopoverAction::OpenPopover(PopoverKind::Audio),
            ),
            DockOverflowControl::Speed => push_menu(
                &mut nodes,
                "ov-speed".into(),
                Some(Icon::Sliders),
                format!(
                    "{} ({:.2}×)…",
                    loc.pick("播放速度", "Playback Speed"),
                    state.speed
                )
                .into(),
                m.paired_key_hint("speed_down", "speed_up"),
                (state.speed - 1.0).abs() > 0.001,
                PopoverAction::OpenPopover(PopoverKind::Speed),
            ),
            DockOverflowControl::StreamVariant => {
                if let Some(var_label) = super::active_stream_variant_label(m) {
                    push_menu(
                        &mut nodes,
                        "ov-variants".into(),
                        Some(Icon::Layers),
                        format!("{} ({var_label})…", loc.pick("清晰度", "Quality")).into(),
                        None,
                        false,
                        PopoverAction::OpenPopover(PopoverKind::Variants),
                    );
                }
            }
            DockOverflowControl::Volume => {
                let silent = state.muted || state.volume <= 0.5;
                let label: SharedString = if silent {
                    loc.pick("取消静音", "Unmute")
                } else {
                    loc.pick("静音", "Mute")
                }
                .into();
                nodes.push(ScrollNode::Action {
                    label,
                    action: PopoverAction::ToggleMute,
                    row: MoreAction::OverflowVolume {
                        muted: state.muted,
                        volume: state.volume,
                    },
                });
            }
            DockOverflowControl::Loop => {
                if !state.is_live {
                    let mode = m.app.effective_playback_mode();
                    push_menu(
                        &mut nodes,
                        "ov-loop".into(),
                        Some(playback_mode_icon(mode)),
                        format!(
                            "{} ({})…",
                            loc.pick("播放模式", "Playback Mode"),
                            on_eof_label(loc, mode),
                        )
                        .into(),
                        m.key_hint("cycle_playback_mode"),
                        mode != OnEof::Pause,
                        PopoverAction::OpenPopover(PopoverKind::PlaybackMode),
                    );
                }
            }
            DockOverflowControl::Favorite => push_menu(
                &mut nodes,
                "ov-fav".into(),
                Some(if is_fav { Icon::StarFill } else { Icon::Star }),
                if is_fav {
                    loc.pick("取消收藏", "Remove Favorite")
                } else {
                    loc.pick("收藏", "Favorite")
                }
                .into(),
                m.key_hint("toggle_favorite"),
                is_fav,
                PopoverAction::ToggleFavorite,
            ),
            DockOverflowControl::MediaInfo => push_menu(
                &mut nodes,
                "ov-info".into(),
                Some(Icon::Info),
                m.info_label().into(),
                m.key_hint("toggle_info"),
                m.overlays.info_open,
                PopoverAction::ToggleInfo,
            ),
            DockOverflowControl::PluginToolbar => {
                for (pid, btn) in m.visible_toolbar_buttons() {
                    let glyph = btn
                        .icon
                        .as_deref()
                        .and_then(Icon::from_name)
                        .or(Some(Icon::Puzzle));
                    push_menu(
                        &mut nodes,
                        SharedString::from(format!("ov-plugin-tb:{pid}:{}", btn.id)),
                        glyph,
                        btn.label.clone().into(),
                        None,
                        btn.active || btn.accent,
                        PopoverAction::PluginToolbar {
                            plugin_id: pid.to_string(),
                            action_id: btn.action_id.clone(),
                        },
                    );
                }
            }
            DockOverflowControl::PluginStatus => {
                for (pid, badge) in m.visible_status_badges() {
                    nodes.push(
                        PluginStatusRow {
                            plugin_id: pid.to_owned(),
                            badge: badge.clone(),
                        }
                        .into_node(MoreStatic::ReadOnlyStatus, MoreAction::Status),
                    );
                }
            }
            DockOverflowControl::PhotoZoom => push_menu(
                &mut nodes,
                "ov-photo-zoom".into(),
                None,
                loc.pick("缩放比例", "Photo Zoom").into(),
                Some(m.photo_zoom_label(f64::from(window.scale_factor())).into()),
                false,
                PopoverAction::OpenPopover(PopoverKind::PhotoZoom),
            ),
            DockOverflowControl::PhotoFit => push_menu(
                &mut nodes,
                "ov-fit".into(),
                Some(Icon::Fit),
                loc.pick("适应窗口", "Fit to Window").into(),
                m.key_hint("fit_image"),
                m.photo_fits_window(),
                PopoverAction::FitImage,
            ),
            DockOverflowControl::PhotoActualSize => push_menu(
                &mut nodes,
                "ov-actual".into(),
                None,
                loc.pick("原始大小 (1:1)", "Actual Size (1:1)").into(),
                m.key_hint("toggle_image_size"),
                m.photo_at_actual_size(f64::from(window.scale_factor())),
                PopoverAction::ToggleImageSize,
            ),
            DockOverflowControl::PhotoRotateCw => push_menu(
                &mut nodes,
                "ov-rot".into(),
                Some(Icon::Rotate),
                crate::ui::strings::actions::action_title(loc, "rotate_cw").into(),
                m.key_hint("rotate_cw"),
                false,
                PopoverAction::RotateCw,
            ),
            DockOverflowControl::PhotoFlipH => push_menu(
                &mut nodes,
                "ov-hflip".into(),
                Some(Icon::FlipH),
                crate::ui::strings::actions::action_title(loc, "toggle_hflip").into(),
                m.key_hint("toggle_hflip"),
                hflip,
                PopoverAction::ToggleHFlip,
            ),
            DockOverflowControl::PhotoFilmstrip => {
                if !m.photo_filmstrip_available() {
                    continue;
                }
                let on = m.settings().photo_filmstrip;
                push_menu(
                    &mut nodes,
                    "ov-filmstrip".into(),
                    Some(Icon::Filmstrip),
                    if on {
                        loc.pick("隐藏缩略图条", "Hide Filmstrip")
                    } else {
                        loc.pick("显示缩略图条", "Show Filmstrip")
                    }
                    .into(),
                    m.key_hint("toggle_filmstrip"),
                    on,
                    PopoverAction::ToggleFilmstrip,
                );
            }
        }
    }

    nodes
}

pub(super) fn render_overflow_volume_row(
    model: &Entity<WindowShell>,
    muted: bool,
    volume: f64,
    kb_focused: bool,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let silent = muted || volume <= 0.5;
    let disp = if muted {
        loc.pick("静音", "Muted").to_string()
    } else {
        format!("{volume:.0}%")
    };
    wrap_row(with_kb_focus_ring(
        hbetween(SPACE_SM)
            .id("ov-vol-row")
            .w_full()
            .flex_wrap()
            .rounded(t.radius_sm)
            .px(px(VOL_ROW_PAD_X))
            .py(px(VOL_ROW_PAD_Y))
            .child(
                hstack(VOL_ROW_PAD_X)
                    .flex_1()
                    .min_w(px(VOL_LABEL_MIN_W))
                    .text_size(t.text_sm)
                    .text_color(t.text_muted)
                    .child(icon(
                        if silent {
                            Icon::VolumeMute
                        } else {
                            Icon::Volume
                        },
                        IconSize::Sm,
                        if silent { t.accent } else { t.text_dim },
                        t,
                    ))
                    .child(ellipsis_text(loc.pick("音量", "Volume")).flex_1()),
            )
            .child(stepper_for(
                "ov-vol",
                disp,
                StepAvailability::between(volume, 0.0, model.read(cx).settings().max_volume()),
                silent,
                loc,
                t,
                cx,
                model_listener(model, |this, _, _, cx| {
                    this.adjust_volume_by(-5., cx);
                }),
                model_listener(model, |this, _, _, cx| {
                    this.adjust_volume_by(5., cx);
                }),
                model_listener(model, |this, _, w, cx| {
                    this.toggle_mute(&ToggleMute, w, cx);
                }),
            )),
        kb_focused,
        t,
    ))
}

pub(super) fn render_eq_section(
    model: &Entity<WindowShell>,
    eq_rows: [(&'static str, EqChannel, i64); 4],
    eq_dirty: bool,
    active_profile: Option<VideoEqProfile>,
    loc: UiLocale,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let header = hbetween(6.)
        .w_full()
        .child(
            hstack(VOL_ROW_PAD_X)
                .flex_1()
                .min_w_0()
                .text_size(t.text_xs)
                .text_color(t.text_dim)
                .child(icon(Icon::Sliders, IconSize::Sm, t.text_faint, t))
                .child(ellipsis_text(loc.pick("画面均衡器", "Video Equalizer")).flex_1()),
        )
        .child(
            div()
                .id("eq-reset-all")
                .flex_none()
                .whitespace_nowrap()
                .text_size(t.text_xs)
                .text_color(if eq_dirty { t.accent } else { t.text_faint })
                .cursor_pointer()
                .hover(|s| s.text_color(t.text))
                .child(loc.pick("重置均衡", "Reset EQ"))
                .on_click(model_listener(model, |this, _, _, cx| {
                    let (out, changes) = this.app.reset_video_eq();
                    this.apply_workbench_changes(changes, None, cx);
                    this.apply_video_eq(out, cx);
                })),
        );

    let profile_chips = div().flex().flex_wrap().gap(px(SPACE_XS)).children(
        VideoEqProfile::ALL
            .into_iter()
            .enumerate()
            .map(|(i, profile)| {
                let active = active_profile == Some(profile);
                chip_button(
                    ("eq-profile", i),
                    video_eq_profile_label(loc, profile),
                    active,
                    t,
                )
                .px(px(EQ_CHIP_PAD_X))
                .text_size(t.text_xs)
                .on_click(model_listener(model, move |this, _, _, cx| {
                    let (out, changes) = this.app.apply_video_eq_profile(profile);
                    this.apply_workbench_changes(changes, None, cx);
                    this.apply_video_eq(out, cx);
                }))
            }),
    );

    let channels: Vec<AnyElement> = eq_rows
        .into_iter()
        .map(|(id, ch, val)| {
            let disp = if val == 0 {
                "0".into()
            } else {
                format!("{val:+}")
            };
            hbetween(SPACE_SM)
                .w_full()
                .flex_wrap()
                .min_h(t.control_h_sm)
                .child(
                    ellipsis_text(ch.label(loc))
                        .flex_1()
                        .min_w(px(EQ_LABEL_MIN_W))
                        .text_size(t.text_sm)
                        .text_color(if val != 0 { t.text } else { t.text_muted }),
                )
                .child(stepper_for(
                    id,
                    disp,
                    StepAvailability::between(val, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
                    val != 0,
                    loc,
                    t,
                    cx,
                    model_listener(model, move |this, _, _, cx| {
                        let (out, changes) = this.app.step_video_eq(ch, -5);
                        this.apply_workbench_changes(changes, None, cx);
                        this.apply_video_eq(out, cx);
                    }),
                    model_listener(model, move |this, _, _, cx| {
                        let (out, changes) = this.app.step_video_eq(ch, 5);
                        this.apply_workbench_changes(changes, None, cx);
                        this.apply_video_eq(out, cx);
                    }),
                    model_listener(model, move |this, _, _, cx| {
                        let (out, changes) = this.app.set_video_eq(ch, 0);
                        this.apply_workbench_changes(changes, None, cx);
                        this.apply_video_eq(out, cx);
                    }),
                ))
                .into_any_element()
        })
        .collect();

    vstack(5.)
        .w_full()
        .px(px(POPOVER_ROW_PAD_X))
        .py(px(SPACE_SM))
        .border_b_1()
        .border_color(t.line)
        .child(header)
        .child(profile_chips)
        .children(channels)
        .into_any_element()
}
