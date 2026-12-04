//! Floating menus anchored directly to their trigger buttons (`t.radius_lg`),
//! plus playback speed, stream quality variant, and plugin toolbar overflow popovers.

mod more;
mod tracks;

use gpui::{
    App, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder, px,
};
use iris_core::library::Kind;
use iris_core::player::{SPEED_STEPS, TrackKind};

use super::WindowShell;
use super::actions::{
    AddTimeMarker, JumpToTime, RotateCw, TakeScreenshot, ToggleHFlip, ToggleInfo, ToggleSlideshow,
    ToggleVFlip,
};
use super::controls::MAX_VISIBLE_TOOLBAR_BUTTONS;
use super::kit::list_row::{select_row, with_kb_focus_ring};
use super::kit::modal::menu_row;
use super::nav::ListCursor;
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
    ToggleSlideshow,
    RotateCw,
    ToggleHFlip,
    ToggleVFlip,
    JumpToTime,
    AddTimeMarker,
    TakeScreenshot,
    ToggleInfo,
    SelectChapter(usize),
}

struct PopoverEntry {
    label: SharedString,
    action: PopoverAction,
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
        PopoverKind::PluginOverflow => 320.,
        _ => 360.,
    };

    let win_sz = window.viewport_size();
    let vw = f32::from(win_sz.width);
    let vh = f32::from(win_sz.height);
    let pop_w = base_pop_w.min((vw - 16.).max(140.));

    let anchor = m.popover_anchor(kind);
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
        let bottom = anchor.map_or_else(
            || m.effective_dock_height(t).max(f32::from(t.dock_h)) + 8.,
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
            render_plugin_overflow_popover(model, t, cx).into_any_element()
        }
    };

    let kb_bar = if matches!(
        kind,
        PopoverKind::Speed | PopoverKind::Variants | PopoverKind::PluginOverflow
    ) || m.overlays.popover_index.is_none()
    {
        None
    } else {
        let entries = m.popover_entries(kind);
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
                this.overlays.popover = None;
                this.overlays.popover_index = None;
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            model_listener(model, |this, _, _, cx| {
                this.overlays.popover = None;
                this.overlays.popover_index = None;
                cx.stop_propagation();
                this.notify_ui(cx);
            }),
        )
        .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
        .child(panel)
}

impl WindowShell {
    fn popover_entries(&self, kind: PopoverKind) -> Vec<PopoverEntry> {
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
                });
                for tr in session.tracks_of(TrackKind::Sub) {
                    out.push(PopoverEntry {
                        label: super::strings::chrome::track_label(loc, tr).into(),
                        action: PopoverAction::SelectSubtitle(tr.id),
                    });
                }
                out.push(PopoverEntry {
                    label: loc
                        .pick("+ 加载外挂字幕…", "+ Load External Subtitle…")
                        .into(),
                    action: PopoverAction::LoadExternalSubtitle,
                });
            }
            PopoverKind::Audio => {
                let session = self.playback_view();
                for tr in session.tracks_of(TrackKind::Audio) {
                    out.push(PopoverEntry {
                        label: super::strings::chrome::track_label(loc, tr).into(),
                        action: PopoverAction::SelectAudioTrack(tr.id),
                    });
                }
                for dev in self.playback().audio_devices() {
                    let label = super::strings::chrome::audio_device_label(loc, dev, false);
                    out.push(PopoverEntry {
                        label: label.clone().into(),
                        action: PopoverAction::SelectAudioDevice {
                            name: dev.name.clone(),
                            osd_label: label,
                        },
                    });
                }
            }
            PopoverKind::Speed => {
                for &speed in SPEED_STEPS {
                    out.push(PopoverEntry {
                        label: format!("{speed:.2}×").into(),
                        action: PopoverAction::SetSpeed(speed),
                    });
                }
            }
            PopoverKind::Variants => {
                if let Some(meta) = self.plugins().active_stream_meta() {
                    for v in &meta.variants {
                        out.push(PopoverEntry {
                            label: v.label.clone().into(),
                            action: PopoverAction::SelectVariant {
                                id: v.id.clone(),
                                label: v.label.clone(),
                            },
                        });
                    }
                }
            }
            PopoverKind::PluginOverflow => {
                for (pid, btn) in self
                    .plugins()
                    .toolbar_buttons()
                    .into_iter()
                    .skip(MAX_VISIBLE_TOOLBAR_BUTTONS)
                {
                    out.push(PopoverEntry {
                        label: btn.label.clone().into(),
                        action: PopoverAction::PluginToolbar {
                            plugin_id: pid.to_string(),
                            action_id: btn.action_id.clone(),
                        },
                    });
                }
            }
            PopoverKind::More => {
                let session = self.playback_view();
                let state = session.state();
                let is_video = session.kind() == Some(Kind::Video);
                let is_photo = session.kind() == Some(Kind::Photo);
                let can_jump_time = matches!(session.kind(), Some(Kind::Video | Kind::Audio))
                    && state.loaded
                    && !state.is_live
                    && state.duration.is_finite()
                    && state.duration > 0.;
                if is_photo {
                    let active = self.catalog_ui.slideshow.is_active();
                    out.push(PopoverEntry {
                        label: if active {
                            loc.pick("暂停幻灯片", "Pause Slideshow")
                        } else {
                            loc.pick("开始幻灯片", "Start Slideshow")
                        }
                        .into(),
                        action: PopoverAction::ToggleSlideshow,
                    });
                }
                out.push(PopoverEntry {
                    label: super::strings::actions::action_title(loc, "rotate_cw").into(),
                    action: PopoverAction::RotateCw,
                });
                out.push(PopoverEntry {
                    label: super::strings::actions::action_title(loc, "toggle_hflip").into(),
                    action: PopoverAction::ToggleHFlip,
                });
                out.push(PopoverEntry {
                    label: super::strings::actions::action_title(loc, "toggle_vflip").into(),
                    action: PopoverAction::ToggleVFlip,
                });
                if can_jump_time {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "jump_to_time").into(),
                        action: PopoverAction::JumpToTime,
                    });
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "add_time_marker").into(),
                        action: PopoverAction::AddTimeMarker,
                    });
                }
                if is_video {
                    out.push(PopoverEntry {
                        label: super::strings::actions::action_title(loc, "take_screenshot").into(),
                        action: PopoverAction::TakeScreenshot,
                    });
                }
                out.push(PopoverEntry {
                    label: super::strings::chrome::media_info_label(loc).into(),
                    action: PopoverAction::ToggleInfo,
                });
                for (i, ch) in state.chapters.iter().enumerate() {
                    out.push(PopoverEntry {
                        label: super::strings::chrome::chapter_title(loc, i, &ch.title).into(),
                        action: PopoverAction::SelectChapter(i),
                    });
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
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectSubtitle(id) => {
                let out = self.app.playback_mut().select_subtitle(id);
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::LoadExternalSubtitle => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.notify_ui(cx);
                self.prompt_load_subtitles(cx);
            }
            PopoverAction::SelectAudioTrack(id) => {
                let out = self.app.playback_mut().select_audio(id);
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectAudioDevice { name, osd_label } => {
                let loc = self.ui_locale();
                let (out, wb) = self.app.set_audio_device(name);
                self.apply_playback_action(out, cx);
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.show_osd(
                    format!("{} · {osd_label}", loc.pick("音频输出", "Audio Output")),
                    cx,
                );
                self.apply_workbench_changes(wb, None, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SetSpeed(speed) => {
                let out = self.app.playback_mut().set_speed(speed);
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.apply_playback_action(out, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectVariant { id, label } => {
                let loc = self.ui_locale();
                self.switch_stream_variant(&id, cx);
                self.overlays.popover_index = None;
                self.show_osd(format!("{} · {label}", loc.pick("清晰度", "Quality")), cx);
                self.notify_ui(cx);
            }
            PopoverAction::PluginToolbar {
                plugin_id,
                action_id,
            } => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.invoke_plugin_action(&plugin_id, &action_id, window, cx);
            }
            PopoverAction::ToggleSlideshow => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.toggle_slideshow(&ToggleSlideshow, window, cx);
            }
            PopoverAction::RotateCw => self.rotate_cw(&RotateCw, window, cx),
            PopoverAction::ToggleHFlip => self.toggle_hflip(&ToggleHFlip, window, cx),
            PopoverAction::ToggleVFlip => self.toggle_vflip(&ToggleVFlip, window, cx),
            PopoverAction::JumpToTime => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.jump_to_time(&JumpToTime, window, cx);
            }
            PopoverAction::AddTimeMarker => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.add_time_marker(&AddTimeMarker, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::TakeScreenshot => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.take_screenshot(&TakeScreenshot, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::ToggleInfo => {
                self.overlays.popover = None;
                self.overlays.popover_index = None;
                self.toggle_info(&ToggleInfo, window, cx);
                self.notify_ui(cx);
            }
            PopoverAction::SelectChapter(i) => {
                let out = self.app.playback_mut().select_chapter(i);
                self.overlays.popover = None;
                self.overlays.popover_index = None;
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
        let mut entries = self.popover_entries(kind);
        let len = entries.len();
        if len == 0 {
            return false;
        }
        match key {
            "up" | "down" => {
                let delta = if key == "down" { 1 } else { -1 };
                self.overlays.popover_index =
                    ListCursor::move_by(self.overlays.popover_index, delta, len);
                self.notify_ui(cx);
                true
            }
            "home" | "end" => {
                self.overlays.popover_index = ListCursor::edge(key == "end", len);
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
    let speed_hint = m.key_hint("speed_up");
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
            this.overlays.popover = None;
            this.overlays.popover_index = None;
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
            this.overlays.popover_index = None;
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

fn render_plugin_overflow_popover(
    model: &Entity<WindowShell>,
    t: ThemeTokens,
    cx: &App,
) -> impl IntoElement {
    let m = model.read(cx);
    let loc = m.ui_locale();
    let focused_ix = m.overlays.popover_index;
    let items: Vec<(String, iris_api::ToolbarButton)> = m
        .plugins()
        .toolbar_buttons()
        .into_iter()
        .skip(MAX_VISIBLE_TOOLBAR_BUTTONS)
        .map(|(pid, b)| (pid.to_string(), b.clone()))
        .collect();
    let empty = items.is_empty();

    let rows = items.into_iter().enumerate().map(|(ix, (pid, btn))| {
        let kb_focused = focused_ix == Some(ix);
        let glyph = btn
            .icon
            .as_deref()
            .and_then(Icon::from_name)
            .or(Some(Icon::Puzzle));
        let stable_id = SharedString::from(format!("plugin-tb-ov:{pid}:{}", btn.id));
        let act = btn.action_id;
        with_kb_focus_ring(
            menu_row(
                stable_id,
                glyph,
                btn.label,
                None,
                btn.active || btn.accent,
                t,
                cx,
            ),
            kb_focused,
            t,
        )
        .on_click(model_listener(model, move |this, _, w, cx| {
            this.overlays.popover = None;
            this.overlays.popover_index = None;
            this.invoke_plugin_action(&pid, &act, w, cx);
        }))
    });

    div()
        .w_full()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(popover_header(
            loc.pick("更多插件工具栏", "More Plugin Actions"),
            None,
            t,
            cx,
        ))
        .child(
            div()
                .id("plugin-overflow-list")
                .w_full()
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .p(px(4.))
                .flex()
                .flex_col()
                .children(rows)
                .when(empty, |d| {
                    d.child(
                        div()
                            .px(px(8.))
                            .py(px(8.))
                            .text_size(t.text_sm)
                            .text_color(t.text_faint)
                            .child(loc.pick("没有更多插件按钮", "No overflow plugin buttons")),
                    )
                }),
        )
}
