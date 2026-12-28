//! Control-row builders for video, audio and photos.

use gpui::{
    AnyElement, App, Entity, IntoElement, ParentElement, Styled, Window, div,
    prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::player::format_time;

use super::super::super::WindowShell;
use super::super::super::actions::ContentIntent;
use super::super::super::kit::{Button, IconSize, ellipsis_text, hstack, icon, text_button, tip};
use super::super::super::state::PopoverKind;
use super::super::super::views::model_listener;
use super::super::fields::{render_plugin_toolbar_slot, speed_button, step_button};
use super::super::{anchor_wrap, render_volume};
use super::{DockVisibility, render_fullscreen_button, render_more_button};
use crate::assets::Icon;
use crate::theme::{ThemeFonts, ThemeTokens};

fn gap(w: f32) -> AnyElement {
    div().flex_none().w(px(w)).into_any_element()
}

fn spacer() -> AnyElement {
    div().flex_1().min_w_0().into_any_element()
}

pub(super) fn build(
    model: &Entity<WindowShell>,
    kind: Kind,
    vis: DockVisibility,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let mut row = match kind {
        Kind::Video | Kind::Audio => av_row(model, kind, vis, t, cx),
        Kind::Photo => photo_row(model, vis, t, window, cx),
    };
    let m = model.read(cx);
    row.push(render_more_button(model, m, t));
    row.push(render_fullscreen_button(model, m, t));
    row
}

fn av_row(
    model: &Entity<WindowShell>,
    kind: Kind,
    vis: DockVisibility,
    t: ThemeTokens,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let state = m.playback_view().state();
    let mut row: Vec<AnyElement> = Vec::with_capacity(16);

    row.push(step_button(model, "prev", -1, t, cx).into_any_element());
    let play = m.content_control(ContentIntent::Pause);
    let paused = play.paused(m);
    let (glyph, label) = if paused {
        (Icon::Play, loc.pick("播放", "Play"))
    } else {
        (Icon::Pause, loc.pick("暂停", "Pause"))
    };
    row.push(
        Button::ghost(play.play_id("play", paused), t)
            .child(icon(glyph, IconSize::Lg, t.text, t))
            .disabled(!play.enabled())
            .aria_label(label)
            .tooltip(m.act_tip(label, play.hint_id()))
            .on_click(model_listener(model, move |this, _, window, cx| {
                this.activate_control(play, window, true, cx);
            })),
    );
    row.push(step_button(model, "next", 1, t, cx).into_any_element());
    if vis.volume_inline() {
        row.push(gap(8.));
        row.push(render_volume(model, vis, t, cx).into_any_element());
    }

    if vis.show_frame_step && !state.is_live {
        for (id, text, tip_label, action, forward) in [
            (
                "frame-back",
                loc.pick("\u{2212}1帧", "\u{2212}1f"),
                loc.pick("上一帧", "Previous Frame"),
                "frame_back",
                false,
            ),
            (
                "frame-fwd",
                loc.pick("+1帧", "+1f"),
                loc.pick("下一帧", "Next Frame"),
                "frame_forward",
                true,
            ),
        ] {
            row.push(
                text_button(id, text, t, cx)
                    .tooltip(m.act_tip(tip_label, action))
                    .on_click(model_listener(model, move |this, _, _, cx| {
                        this.frame_step(forward, cx)
                    })),
            );
        }
    }

    if !state.is_live {
        match state.ab_start {
            Some(start) if vis.show_ab_range => {
                row.push(ab_range(model, m, start, state.ab_end, t, cx));
            }
            None if vis.show_idle_ab_loop => row.push(
                text_button("native-ab-set", "A-B", t, cx)
                    .tooltip(m.act_tip(loc.pick("设置 A 点", "Set Point A"), "cycle_ab_loop"))
                    .on_click(model_listener(model, |this, _, _, cx| {
                        this.cycle_ab_loop(cx)
                    })),
            ),
            _ => {}
        }
    }

    row.push(spacer());
    row.extend(plugin_buttons(model, vis, t, cx));

    if kind == Kind::Video && vis.show_subtitles {
        row.push(panel_button(
            model,
            m,
            "subs",
            Icon::Subtitles,
            loc.pick("字幕", "Subtitles"),
            PopoverKind::Subtitles,
            t,
        ));
    }
    if vis.show_audio_track {
        row.push(panel_button(
            model,
            m,
            "audio",
            Icon::Audio,
            loc.pick("音轨", "Audio"),
            PopoverKind::Audio,
            t,
        ));
    }
    if vis.show_speed {
        row.push(speed_button(model, state.speed, t, cx).into_any_element());
    }
    row
}

fn plugin_buttons(
    model: &Entity<WindowShell>,
    vis: DockVisibility,
    t: ThemeTokens,
    cx: &App,
) -> Option<AnyElement> {
    (vis.toolbar_inline > 0)
        .then(|| render_plugin_toolbar_slot(model, vis.toolbar_inline, t, cx).into_any_element())
}

fn panel_button(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    id: &'static str,
    glyph: Icon,
    label: &'static str,
    kind: PopoverKind,
    t: ThemeTokens,
) -> AnyElement {
    let button = Button::icon(id, glyph, t)
        .aria_label(label)
        .aria_expanded(m.overlays.popover == Some(kind))
        .selected(m.overlays.popover == Some(kind))
        .tooltip(tip(label, None))
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.toggle_popover(kind, w, cx);
        }));
    anchor_wrap(m.chrome.probes.popover_slot(kind), button).into_any_element()
}

/// `A 04:12 ×` until point B exists, then `04:12–06:30 ×`. The text sets B, the cross clears.
fn ab_range(
    model: &Entity<WindowShell>,
    m: &WindowShell,
    start: f64,
    end: Option<f64>,
    t: ThemeTokens,
    cx: &App,
) -> AnyElement {
    let loc = m.ui_locale();
    let a = format_time(start);
    let label = match end {
        Some(end) => div()
            .px(px(6.))
            .child(format!("{a}\u{2013}{}", format_time(end)))
            .into_any_element(),
        None => text_button("native-ab", format!("A {a}"), t, cx)
            .text_color(t.text)
            .tooltip(m.act_tip(loc.pick("设置 B 点", "Set Point B"), "cycle_ab_loop"))
            .on_click(model_listener(model, |this, _, _, cx| {
                this.cycle_ab_loop(cx)
            })),
    };
    hstack(0.)
        .flex_none()
        .whitespace_nowrap()
        .font_family(ThemeFonts::of(cx).mono)
        .text_size(t.text_sm)
        .text_color(t.text)
        .child(label)
        .child(
            Button::compact_icon("native-ab-clear", Icon::Close, t)
                .tooltip(m.act_tip(
                    if end.is_some() {
                        loc.pick("停止循环", "Stop Looping")
                    } else {
                        loc.pick("清除 A 点", "Clear Point A")
                    },
                    "clear_ab_loop",
                ))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.clear_ab_loop(cx)
                })),
        )
        .into_any_element()
}

fn photo_row(
    model: &Entity<WindowShell>,
    vis: DockVisibility,
    t: ThemeTokens,
    window: &Window,
    cx: &App,
) -> Vec<AnyElement> {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let session = m.playback_view();
    let mut row: Vec<AnyElement> = Vec::with_capacity(14);

    row.push(step_button(model, "prev", -1, t, cx).into_any_element());
    row.push(step_button(model, "next", 1, t, cx).into_any_element());

    let (pos, total) = match m.app.selected_photo_index() {
        Some(index) => (
            (index + 1).to_string(),
            m.catalog().photos_from(0).len().to_string(),
        ),
        None => m.catalog().photo_counter_strings(
            session.current_media_uri().as_ref(),
            session.current().is_some(),
            session.current_uri().is_some(),
        ),
    };
    row.push(
        ellipsis_text(format!("{pos} / {total}"))
            .px(px(6.))
            .font_family(ThemeFonts::of(cx).mono)
            .text_size(t.text_sm)
            .text_color(t.text_dim)
            .into_any_element(),
    );
    row.push(spacer());
    row.extend(plugin_buttons(model, vis, t, cx));
    if m.catalog().photo_filter().active() {
        row.push(
            hstack(2.)
                .flex_none()
                .whitespace_nowrap()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .when(vis.show_photo_labels, |d| {
                    d.child(loc.pick("已筛选", "Filtered"))
                })
                .child(
                    Button::compact_icon("photo-filter-clear", Icon::Close, t)
                        .aria_label(loc.pick("清除筛选", "Clear Filters"))
                        .tooltip(tip(loc.pick("清除筛选", "Clear Filters"), None))
                        .on_click(model_listener(model, |this, _, _, cx| {
                            this.change_photo_filter(Default::default(), cx);
                        })),
                )
                .into_any_element(),
        );
    }

    let animation = m.content_control(ContentIntent::Pause);
    let slideshow = m.content_control(ContentIntent::Slideshow);
    for play in [
        animation.plays_animation().then_some(animation),
        (slideshow.enabled() && !slideshow.paused(m)).then_some(slideshow),
    ]
    .into_iter()
    .flatten()
    {
        let animation = play.plays_animation();
        let paused = play.paused(m);
        let label = match (animation, paused) {
            (true, true) => loc.pick("播放动图", "Play Animation"),
            (true, false) => loc.pick("暂停动图", "Pause Animation"),
            (false, _) => loc.pick("暂停幻灯片", "Pause Slideshow"),
        };
        row.push(
            hstack(2.)
                .flex_none()
                .whitespace_nowrap()
                .text_size(t.text_sm)
                .text_color(t.text_dim)
                .when(!animation && vis.show_photo_labels, |d| {
                    d.child(format!(
                        "{} {}",
                        loc.pick("幻灯片", "Slideshow"),
                        m.catalog_ui.slideshow.interval().label(loc)
                    ))
                })
                .child(
                    Button::icon(
                        play.play_id(
                            if animation {
                                "photo-play"
                            } else {
                                "slideshow-pause"
                            },
                            paused,
                        ),
                        if paused { Icon::Play } else { Icon::Pause },
                        t,
                    )
                    .aria_label(label)
                    .tooltip(m.act_tip(label, play.hint_id()))
                    .on_click(model_listener(
                        model,
                        move |this, _, window, cx| {
                            this.activate_control(play, window, true, cx);
                        },
                    )),
                )
                .into_any_element(),
        );
    }

    if vis.show_photo_zoom {
        let button = text_button(
            "photo-zoom",
            m.photo_zoom_control_label(f64::from(window.scale_factor())),
            t,
            cx,
        )
        .selected(m.overlays.popover == Some(PopoverKind::PhotoZoom))
        .tooltip(tip(
            loc.pick("缩放，右键适应窗口", "Zoom, right-click to fit"),
            None,
        ))
        .on_click_and_right_down(
            model_listener(model, |this, _, w, cx| {
                this.toggle_popover(PopoverKind::PhotoZoom, w, cx);
            }),
            model_listener(model, |this, _, _, cx| {
                this.dismiss_popover(cx);
                this.fit_image(cx);
                this.notify_ui(cx);
                cx.stop_propagation();
            }),
        );
        row.push(
            anchor_wrap(m.chrome.probes.popover_slot(PopoverKind::PhotoZoom), button)
                .into_any_element(),
        );
    }
    if vis.show_photo_rotate {
        row.push(
            Button::icon("rotate", Icon::Rotate, t)
                .tooltip(m.act_tip(loc.pick("顺时针旋转", "Rotate Clockwise"), "rotate_cw"))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.rotate_media(true, cx);
                })),
        );
    }
    if vis.show_photo_filmstrip && m.photo_filmstrip_available() {
        let on = m.settings().photo_filmstrip;
        row.push(
            Button::icon(("filmstrip", usize::from(on)), Icon::Filmstrip, t)
                .selected(on)
                .tooltip(m.act_tip(loc.pick("胶片条", "Filmstrip"), "toggle_filmstrip"))
                .on_click(model_listener(model, |this, _, _, cx| {
                    this.toggle_filmstrip(cx)
                })),
        );
    }
    row
}
