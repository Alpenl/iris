//! "More": what the control bar has no room for, then everything used now and then.

use gpui::{
    App, Context, InteractiveElement, IntoElement, MouseButton, ParentElement, SharedString,
    Styled, Window, div, px,
};
use iris_app::playback::deinterlace_label;
use iris_app::{EqChannel, PlaybackActionOutcome, SlideshowInterval, UiLocale};
use iris_app::{WorkbenchDomainChanges, video_eq_profile_label};
use iris_core::library::Kind;
use iris_core::photo::PhotoBackground;
use iris_core::player::{AspectMode, TrackKind, format_time};
use iris_core::settings::{DeinterlaceMode, MAX_VIDEO_EQ, VideoEqProfile};

use super::menu::{MenuRow, PAD_X, RowTail, row_shell};
use super::{ICON_INDENT, MenuNode, PopoverAction, PopoverSection, menus};
use crate::assets::Icon;
use crate::ui::WindowShell;
use crate::ui::actions::ContentIntent;
use crate::ui::controls::{DockOverflowControl, DockVisibility};
use crate::ui::kit::form::{StepAvailability, segmented, stepper_for};
use crate::ui::kit::{Button, ButtonSize, ButtonVariant, IconSize, ellipsis_text, hbetween, icon};
use crate::ui::state::{ChapterTarget, PopoverKind};
use crate::ui::strings::chrome::{chapter_title, media_info_label, speed_label, track_name};
use crate::ui::views::model_listener;

pub(super) fn more_nodes(m: &WindowShell, window: &Window, cx: &App) -> Vec<MenuNode> {
    let session = m.playback_view();
    let kind = session.kind();
    let visibility = m.current_dock_visibility(window);
    let overflow = kind
        .zip(visibility)
        .map(|(kind, vis)| vis.overflow_controls(kind))
        .unwrap_or_default();
    // Groups are separated by a line only where both sides have something to show.
    let mut groups = vec![overflow_nodes(m, &overflow), plugin_line(m, window)];
    match kind {
        Some(Kind::Photo) => {
            groups.push(slideshow_nodes(m));
            groups.push(photo_tools(m));
        }
        Some(Kind::Video) => {
            groups.push(quality_line(m));
            groups.push(vec![aspect_node(m), transform_node(m)]);
        }
        _ => {}
    }
    groups.push(tool_nodes(m, kind, visibility, cx));
    let mut nodes = Vec::new();
    for group in groups.into_iter().filter(|group| !group.is_empty()) {
        if !nodes.is_empty() {
            nodes.push(MenuNode::divider());
        }
        nodes.extend(group);
    }
    if matches!(kind, Some(Kind::Video | Kind::Photo)) {
        nodes.extend(picture_options(m, kind == Some(Kind::Photo)));
    }
    nodes
}

/// "More options" closes a panel: rarely touched settings, with a count of what was changed.
pub(super) fn more_options_row(loc: UiLocale, changed: usize, open: bool) -> [MenuNode; 2] {
    let count: Option<SharedString> = (changed > 0).then(|| {
        match loc {
            UiLocale::ZhHans => format!("改过 {changed} 项"),
            UiLocale::En => format!("{changed} changed"),
        }
        .into()
    });
    [
        MenuNode::divider(),
        MenuNode::row(
            MenuRow {
                id: "popover-more-options".into(),
                icon: None,
                indent: 0.,
                tail: RowTail::More {
                    changed: count,
                    open,
                },
            },
            loc.pick("更多选项", "More Options"),
            PopoverAction::ToggleSection(PopoverSection::MoreOptions),
        ),
    ]
}

/// Controls the bar dropped at this width, most used first.
fn overflow_nodes(m: &WindowShell, overflow: &[DockOverflowControl]) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let current = |kind: TrackKind| {
        session
            .tracks_of(kind)
            .into_iter()
            .find(|track| track.selected)
            .map(|track| track_name(loc, track))
    };
    let off = || loc.pick("关闭", "Off").to_owned();
    let panel = |id: &'static str, glyph, label: &'static str, value: String, kind| {
        MenuNode::value(
            id,
            Some(glyph),
            label,
            value,
            None,
            PopoverAction::OpenPopover(kind),
        )
    };
    overflow
        .iter()
        .filter_map(|control| match control {
            DockOverflowControl::Subtitles => Some(panel(
                "more-subtitles",
                Icon::Subtitles,
                if session.kind() == Some(Kind::Audio) {
                    loc.pick("歌词轨道", "Lyrics Track")
                } else {
                    loc.pick("字幕", "Subtitles")
                },
                current(TrackKind::Sub)
                    .filter(|_| state.subs_visible)
                    .unwrap_or_else(off),
                PopoverKind::Subtitles,
            )),
            DockOverflowControl::AudioTrack => Some(panel(
                "more-audio",
                Icon::Audio,
                loc.pick("音轨", "Audio Track"),
                current(TrackKind::Audio)
                    .unwrap_or_else(|| loc.pick("没有音轨", "No Audio").to_owned()),
                PopoverKind::Audio,
            )),
            DockOverflowControl::Speed => Some(panel(
                "more-speed",
                Icon::Next,
                loc.pick("倍速", "Speed"),
                speed_label(state.speed),
                PopoverKind::Speed,
            )),
            DockOverflowControl::Volume => Some(volume_node(loc, state.muted, state.volume)),
            DockOverflowControl::PhotoZoom => Some(panel(
                "more-zoom",
                Icon::Fit,
                loc.pick("缩放", "Zoom"),
                m.photo_zoom_control_label(m.photo_backing_scale()),
                PopoverKind::PhotoZoom,
            )),
            DockOverflowControl::PhotoRotateCw => Some(MenuNode::action(
                "more-rotate",
                Icon::Rotate,
                loc.pick("旋转 90°", "Rotate 90°"),
                m.key_hint("rotate_cw"),
                PopoverAction::stay("rotate_cw"),
            )),
            DockOverflowControl::PhotoFilmstrip if m.photo_filmstrip_available() => {
                Some(MenuNode::action(
                    "more-filmstrip",
                    Icon::Filmstrip,
                    if m.settings().photo_filmstrip {
                        loc.pick("隐藏胶片条", "Hide Filmstrip")
                    } else {
                        loc.pick("显示胶片条", "Show Filmstrip")
                    },
                    m.key_hint("toggle_filmstrip"),
                    PopoverAction::stay("toggle_filmstrip"),
                ))
            }
            DockOverflowControl::PhotoFilmstrip => None,
        })
        .collect()
}

fn volume_node(loc: UiLocale, muted: bool, volume: f64) -> MenuNode {
    let silent = muted || volume <= 0.5;
    MenuNode::custom(
        loc.pick("音量", "Volume"),
        PopoverAction::stay("toggle_mute"),
        move |state, model, t, cx| {
            row_shell("more-volume".into(), 36., 0., &state, model, t)
                .on_mouse_down(
                    MouseButton::Right,
                    model_listener(model, |this, _, _, cx| {
                        this.reset_volume(cx);
                        cx.stop_propagation();
                    }),
                )
                .text_color(t.text)
                .child(icon(
                    if silent {
                        Icon::VolumeMute
                    } else {
                        Icon::Volume
                    },
                    IconSize::Sm,
                    t.text_dim,
                    t,
                ))
                .child(ellipsis_text(state.label.clone()).flex_1())
                .child(stepper_for(
                    "more-volume-step",
                    if muted {
                        loc.pick("静音", "Muted").to_owned()
                    } else {
                        format!("{volume:.0}%")
                    },
                    StepAvailability::between(volume, 0., model.read(cx).settings().max_volume()),
                    false,
                    loc,
                    t,
                    cx,
                    model_listener(model, |this, _, _, cx| this.adjust_volume_by(-5., cx)),
                    model_listener(model, |this, _, _, cx| this.adjust_volume_by(5., cx)),
                    |_, _, _| {},
                ))
                .into_any_element()
        },
    )
}

fn plugin_line(m: &WindowShell, window: &Window) -> Vec<MenuNode> {
    let count = menus::plugin_nodes(m, window)
        .iter()
        .filter(|node| !matches!(node, MenuNode::Grid(..)))
        .count();
    if count == 0 {
        return Vec::new();
    }
    let loc = m.ui_locale();
    vec![MenuNode::value(
        "more-plugins",
        Some(Icon::Puzzle),
        loc.pick("插件", "Plugins"),
        "",
        None,
        PopoverAction::OpenPopover(PopoverKind::PluginOverflow),
    )]
}

/// One line with the current quality. A stream with a single quality has nothing to choose.
fn quality_line(m: &WindowShell) -> Vec<MenuNode> {
    let Some(current) = m.stream_variant_control_label() else {
        return Vec::new();
    };
    let open = m.overlays.popover_view.is_open(PopoverSection::Quality);
    let mut nodes = vec![MenuNode::value(
        "more-quality",
        Some(Icon::Layers),
        m.ui_locale().pick("清晰度", "Quality"),
        current,
        Some(open),
        PopoverAction::ToggleSection(PopoverSection::Quality),
    )];
    if open {
        nodes.extend(menus::quality_nodes(m, ICON_INDENT));
    }
    nodes
}

fn aspect_node(m: &WindowShell) -> MenuNode {
    let loc = m.ui_locale();
    MenuNode::segments(
        "aspect-opt",
        loc.pick("画面比例", "Aspect Ratio"),
        vec![
            (loc.pick("原始", "Orig"), AspectMode::Original),
            ("16:9", AspectMode::Ratio16x9),
            ("4:3", AspectMode::Ratio4x3),
            ("21:9", AspectMode::Ratio21x9),
            (loc.pick("裁剪", "Crop"), AspectMode::FillCrop),
        ],
        m.playback_view().state().aspect,
        None,
        |this, mode, cx| {
            let out = this.app.playback_mut().set_aspect(mode);
            this.apply_playback_action(out, cx);
            this.notify_ui(cx);
        },
    )
}

fn button_strip(buttons: Vec<(&'static str, &'static str, bool)>) -> MenuNode {
    MenuNode::block(move |model, t, _| {
        div()
            .w_full()
            .flex_none()
            .px(px(PAD_X))
            .pb(px(6.))
            .flex()
            .gap(px(4.))
            .children(buttons.iter().map(|&(action, label, on)| {
                div().flex_1().min_w_0().flex().flex_col().child(
                    Button::text(action, label, ButtonVariant::Secondary, ButtonSize::Sm, t)
                        .selected(on)
                        .on_click(model_listener(model, move |this, _, w, cx| {
                            this.dispatch_action_id(action, w, cx);
                        })),
                )
            }))
            .into_any_element()
    })
}

fn transform_node(m: &WindowShell) -> MenuNode {
    let loc = m.ui_locale();
    let (hflip, vflip) = m.playback_view().display_flips();
    button_strip(vec![
        ("rotate_cw", loc.pick("旋转 90°", "Rotate 90°"), false),
        (
            "toggle_hflip",
            loc.pick("水平翻转", "Flip Horizontal"),
            hflip,
        ),
        ("toggle_vflip", loc.pick("垂直翻转", "Flip Vertical"), vflip),
    ])
}

fn photo_tools(m: &WindowShell) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let mut nodes = Vec::new();
    if m.can_open_gallery() {
        nodes.push(MenuNode::action(
            "more-gallery",
            Icon::Filmstrip,
            loc.pick("照片图库", "Photo Gallery"),
            m.key_hint("photo_gallery"),
            PopoverAction::dismiss("photo_gallery"),
        ));
    }
    if m.photos.comparing() || m.can_compare_photos() {
        nodes.push(MenuNode::action(
            "more-compare",
            Icon::Photo,
            if m.photos.comparing() {
                loc.pick("结束比较", "Stop Comparing")
            } else {
                loc.pick("并排比较", "Compare Side by Side")
            },
            m.key_hint("photo_compare"),
            PopoverAction::dismiss("photo_compare"),
        ));
    }
    if !m.photo_ready() {
        return nodes;
    }
    let (hflip, vflip) = m.playback_view().display_flips();
    nodes.push(button_strip(vec![
        (
            "toggle_hflip",
            loc.pick("水平翻转", "Flip Horizontal"),
            hflip,
        ),
        ("toggle_vflip", loc.pick("垂直翻转", "Flip Vertical"), vflip),
    ]));
    nodes
}

fn slideshow_nodes(m: &WindowShell) -> Vec<MenuNode> {
    if !m.content_control(ContentIntent::Slideshow).enabled() {
        return Vec::new();
    }
    let loc = m.ui_locale();
    let playing = m.catalog_ui.slideshow.is_active();
    let interval = m.catalog_ui.slideshow.interval();
    let mut nodes = vec![
        MenuNode::action(
            "more-slideshow",
            if playing { Icon::Pause } else { Icon::Play },
            if playing {
                loc.pick("暂停幻灯片", "Pause Slideshow")
            } else {
                loc.pick("播放幻灯片", "Play Slideshow")
            },
            m.key_hint("toggle_slideshow"),
            PopoverAction::dismiss("toggle_slideshow"),
        ),
        MenuNode::block(move |model, t, _| {
            hbetween(8.)
                .w_full()
                .flex_none()
                .min_h(super::menu::scaled(36., t))
                .px(px(PAD_X))
                .text_size(t.text_md)
                .text_color(t.text)
                .child(ellipsis_text(loc.pick("每张停留", "Each Photo")).flex_1())
                .child(segmented(
                    "slideshow-interval",
                    &[
                        SlideshowInterval::Sec3,
                        SlideshowInterval::Sec5,
                        SlideshowInterval::Sec10,
                    ]
                    .map(|value| (value.label(loc), value)),
                    interval,
                    t,
                    model,
                    |this, value, _, cx| this.set_slideshow_interval(value, cx),
                ))
                .into_any_element()
        }),
    ];
    if m.playback().photo_selection_uri().is_some() {
        nodes.push(MenuNode::switch(
            "more-shuffle",
            loc.pick("随机顺序", "Shuffle"),
            None,
            m.catalog_ui.slideshow.shuffled(),
            PopoverAction::stay("photo_shuffle"),
        ));
    }
    nodes
}

fn tool_nodes(
    m: &WindowShell,
    kind: Option<Kind>,
    visibility: Option<DockVisibility>,
    cx: &App,
) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let session = m.playback_view();
    let state = session.state();
    let timed = matches!(kind, Some(Kind::Video | Kind::Audio)) && session.is_loaded();
    let mut nodes = Vec::new();
    if matches!(kind, Some(Kind::Video | Kind::Photo)) {
        nodes.push(MenuNode::action(
            "more-screenshot",
            Icon::Camera,
            loc.pick("截图", "Screenshot"),
            m.key_hint("take_screenshot"),
            PopoverAction::dismiss("take_screenshot"),
        ));
    }
    if m.can_jump_now() {
        nodes.push(MenuNode::action(
            "more-jump",
            Icon::Next,
            loc.pick("跳转到", "Jump to"),
            m.key_hint("jump_to_time"),
            PopoverAction::dismiss("jump_to_time"),
        ));
    } else if timed {
        let state_is_live = state.is_live;
        // A block has no action or keyboard slot, even when the stream reports a duration.
        nodes.push(MenuNode::block(move |_, t, _| {
            hbetween(8.)
                .w_full()
                .px(px(PAD_X))
                .py(px(6.))
                .text_size(t.text_md)
                .text_color(t.text_faint)
                .child(
                    crate::ui::kit::hstack(8.)
                        .child(icon(Icon::Next, IconSize::Sm, t.text_faint, t))
                        .child(loc.pick("跳转到", "Jump to")),
                )
                .child(if state_is_live {
                    loc.pick("直播", "Live")
                } else {
                    loc.pick("时长未知", "Unknown duration")
                })
                .into_any_element()
        }));
    }
    nodes.extend(chapter_nodes(m));
    if timed
        && !state.is_live
        && let Some(vis) = visibility
    {
        if kind == Some(Kind::Video) && m.settings().dock_precision_controls && !vis.show_frame_step
        {
            for (action, icon, label) in [
                (
                    "frame_back",
                    Icon::Prev,
                    loc.pick("上一帧", "Previous Frame"),
                ),
                (
                    "frame_forward",
                    Icon::Next,
                    loc.pick("下一帧", "Next Frame"),
                ),
            ] {
                nodes.push(MenuNode::action(
                    action,
                    icon,
                    label,
                    m.key_hint(action),
                    PopoverAction::stay(action),
                ));
            }
        }
        if !vis.show_ab_range && !vis.show_idle_ab_loop && state.ab_end.is_none() {
            nodes.push(MenuNode::action(
                "more-ab-set",
                Icon::Repeat,
                if state.ab_start.is_some() {
                    loc.pick("设置 B 点", "Set Point B")
                } else {
                    loc.pick("A-B 循环 · 设置 A 点", "A-B Loop · Set Point A")
                },
                m.key_hint("cycle_ab_loop"),
                PopoverAction::dismiss("cycle_ab_loop"),
            ));
        }
        if let Some(start) = state.ab_start {
            let a = format_time(start);
            let value = match state.ab_end {
                Some(end) => format!("{a}–{}", format_time(end)),
                None => format!("A {a}"),
            };
            nodes.push(MenuNode::row(
                MenuRow {
                    id: "more-ab-loop".into(),
                    icon: Some(Icon::Repeat),
                    indent: 0.,
                    tail: RowTail::Clear {
                        value: value.into(),
                        verb: loc.pick("清除", "Clear"),
                    },
                },
                loc.pick("A-B 循环", "A-B Loop"),
                PopoverAction::stay("clear_ab_loop"),
            ));
        }
    }
    if timed {
        nodes.push(MenuNode::action(
            "more-notes",
            Icon::PanelRight,
            loc.pick("笔记", "Notes"),
            None,
            PopoverAction::OpenNotes,
        ));
    }
    nodes.push(MenuNode::action(
        "more-info",
        Icon::Info,
        media_info_label(loc),
        m.key_hint("toggle_info"),
        PopoverAction::dismiss("toggle_info"),
    ));
    // Windows title bars have no room for these; macOS uses its own full screen button.
    if crate::platform::IS_WINDOWS && kind.is_some() && cx.displays().len() > 1 {
        for (action, label) in [
            (
                "fullscreen_display_1",
                loc.pick("在显示器 1 全屏", "Full Screen on Display 1"),
            ),
            (
                "fullscreen_display_2",
                loc.pick("在显示器 2 全屏", "Full Screen on Display 2"),
            ),
        ] {
            nodes.push(MenuNode::action(
                action,
                Icon::Fullscreen,
                label,
                m.key_hint(action),
                PopoverAction::dismiss(action),
            ));
        }
    }
    nodes
}

fn chapter_nodes(m: &WindowShell) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    if state.chapters.is_empty() {
        return Vec::new();
    }
    let current = usize::try_from(state.current_chapter).ok();
    let title = current
        .and_then(|ix| Some(chapter_title(loc, ix, &state.chapters.get(ix)?.title)))
        .unwrap_or_default();
    let open = m.overlays.popover_view.is_open(PopoverSection::Chapters);
    let mut nodes = vec![MenuNode::value(
        "more-chapters",
        Some(Icon::Menu),
        loc.pick("章节", "Chapters"),
        title,
        Some(open),
        PopoverAction::ToggleSection(PopoverSection::Chapters),
    )];
    if open {
        let generation = m.playback().committed_generation();
        nodes.extend(state.chapters.iter().enumerate().map(|(ix, chapter)| {
            let target = ChapterTarget::new(generation, ix, chapter.time);
            MenuNode::choice(
                format!("chapter:{generation}:{ix}"),
                chapter_title(loc, ix, &chapter.title),
                Some(format_time(chapter.time).into()),
                current == Some(ix),
                ICON_INDENT,
                PopoverAction::SelectChapter(target),
            )
        }));
    }
    nodes
}

fn picture_options(m: &WindowShell, photo: bool) -> Vec<MenuNode> {
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let deinterlace = m.settings().deinterlace;
    let channels = EqChannel::ALL.map(|channel| (channel, channel.value(state)));
    let adjusted = channels.iter().filter(|(_, value)| *value != 0).count();
    let changed = adjusted
        + usize::from(if photo {
            m.photo_ready() && m.playback_view().photo_background() != PhotoBackground::default()
        } else {
            deinterlace != DeinterlaceMode::default()
        });
    let open = m.overlays.popover_view.is_open(PopoverSection::MoreOptions);
    let mut nodes = Vec::from(more_options_row(loc, changed, open));
    if !open {
        return nodes;
    }
    if photo && m.photo_ready() {
        nodes.push(MenuNode::segments(
            "photo-background",
            loc.pick("透明部分的底色", "Behind Transparent Areas"),
            vec![
                (loc.pick("深色", "Dark"), PhotoBackground::Dark),
                (loc.pick("浅色", "Light"), PhotoBackground::Light),
                (loc.pick("棋盘格", "Checker"), PhotoBackground::Checker),
            ],
            m.playback_view().photo_background(),
            None,
            |this, mode, cx| {
                this.set_photo_background(mode, cx);
            },
        ));
    }
    nodes.push(MenuNode::segments(
        "eq-profile",
        loc.pick("画面调节", "Picture"),
        VideoEqProfile::ALL
            .map(|profile| (video_eq_profile_label(loc, profile), Some(profile)))
            .to_vec(),
        VideoEqProfile::from_eq_values(
            state.eq_brightness,
            state.eq_contrast,
            state.eq_saturation,
            state.eq_gamma,
        ),
        (adjusted > 0).then_some((loc.pick("还原", "Reset"), |this, cx| {
            let change = this.app.reset_video_eq();
            apply_picture(this, change, cx);
        })),
        |this, profile, cx| {
            if let Some(profile) = profile {
                let change = this.app.apply_video_eq_profile(profile);
                apply_picture(this, change, cx);
            }
        },
    ));
    let ids = ["eq-bri", "eq-con", "eq-sat", "eq-gam"];
    nodes.extend(ids.into_iter().zip(channels).map(|(id, (channel, value))| {
        MenuNode::stepper(
            id,
            channel.label(loc),
            if value == 0 {
                "0".to_owned()
            } else {
                format!("{value:+}")
            },
            (value, -MAX_VIDEO_EQ, MAX_VIDEO_EQ),
            value != 0,
            loc,
            move |this, direction, cx| {
                let change = this.app.step_video_eq(channel, direction as i64 * 5);
                apply_picture(this, change, cx);
            },
            move |this, cx| {
                let change = this.app.set_video_eq(channel, 0);
                apply_picture(this, change, cx);
            },
        )
    }));
    if !photo {
        nodes.push(MenuNode::segments(
            "deinterlace-opt",
            loc.pick("隔行画面修复", "Deinterlace"),
            [
                DeinterlaceMode::Auto,
                DeinterlaceMode::Yes,
                DeinterlaceMode::No,
            ]
            .map(|mode| (deinterlace_label(loc, mode), mode))
            .to_vec(),
            deinterlace,
            None,
            |this, mode, cx| {
                let (out, wb) = this.app.set_deinterlace(mode);
                this.apply_playback_action(out, cx);
                this.apply_workbench_changes(wb, None, cx);
            },
        ));
    }
    nodes
}

fn apply_picture(
    this: &mut WindowShell,
    (out, changes): (PlaybackActionOutcome, WorkbenchDomainChanges),
    cx: &mut Context<WindowShell>,
) {
    this.apply_workbench_changes(changes, None, cx);
    this.apply_playback_action(out, cx);
    this.notify_ui(cx);
}
