//! A load-local audio menu. Reopening allocates new button identities so a
//! retained accessibility action cannot select a row in a replacement list.
use super::{Desktop, command_button};
use crate::ui::kit::{
    self, BadgeTone, BannerTone, ButtonSize, ButtonStyle, ButtonVariant, Glyph, IconSize,
};
use gpui::{
    Context, FocusHandle, KeyDownEvent, Role, ScrollHandle, Window, div, prelude::*, px, rgba,
};
use iris_app::{Action, AudioTrack, LoadId};
use std::rc::Rc;

pub(super) const VOLUME_BAR_COUNT: usize = 10;
const VOLUME_BOOST_NORMAL_BARS: usize = 7;

pub(in crate::ui) struct AudioControls {
    pub(super) mute: FocusHandle,
    pub(super) settings: FocusHandle,
    panel: Option<Rc<Panel>>,
}

struct Panel {
    id: LoadId,
    tracks: Option<AudioTrack>,
    prior: FocusHandle,
    handles: Vec<FocusHandle>,
    scroll: ScrollHandle,
}

impl AudioControls {
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            // Equal indices keep these two buttons in their rendered order.
            settings: cx.focus_handle().tab_index(6).tab_stop(true),
            mute: cx.focus_handle().tab_index(6).tab_stop(true),
            panel: None,
        }
    }

    pub(in crate::ui) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(in crate::ui) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        if let Some(panel) = self.panel.take() {
            if panel.handles.iter().any(|h| h.is_focused(window)) {
                window.focus(&panel.prior, cx);
            }
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Item {
    Boost,
    Earlier,
    Later,
    Reset,
    Track(AudioTrack),
    Close,
}

fn shortcut(key: &str, shift: bool, held: bool) -> Option<Item> {
    match (key, shift) {
        ("z", false) => Some(Item::Earlier),
        ("x", false) => Some(Item::Later),
        ("z", true) if !held => Some(Item::Reset),
        _ => None,
    }
}

pub(super) fn delay_label(ms: i16) -> String {
    let seconds = f64::from(ms) / 1000.;
    if ms % 10 == 0 {
        format!("{seconds:+.2}s")
    } else {
        format!("{seconds:+.3}s")
    }
}

impl Desktop {
    // Speed and audio share keyboard eligibility. Explicit pointer and
    // accessibility actions may still move focus out of input navigation.
    pub(in crate::ui) fn transport_shortcuts_available(&self, window: &Window) -> bool {
        !self.modal_open()
            && !self.choosing
            && !self.inputs.focused(window)
            && !self.player.state().still_image
    }

    fn audio_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let action = match item {
            Item::Boost => self.player.toggle_volume_boost(),
            Item::Earlier => self.player.adjust_audio_delay(-50),
            Item::Later => self.player.adjust_audio_delay(50),
            Item::Reset => Action::AudioDelayMs(0),
            Item::Track(choice) => {
                self.audio_controls.dismiss(window, cx);
                Action::SelectAudio(choice)
            }
            Item::Close => return self.audio_controls.dismiss(window, cx),
        };
        self.perform(action, cx);
    }

    pub(super) fn audio_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.transport_shortcuts_available(window) {
            return false;
        }
        let key = &event.keystroke;
        if let Some(item) = shortcut(&key.key, key.modifiers.shift, event.is_held) {
            self.audio_item(item, window, cx);
            return true;
        }
        false
    }

    pub(in crate::ui) fn show_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.media.as_ref().map(|media| media.id()) else {
            return;
        };
        if !self.player.is_current(id)
            || self.modal_open()
            || self.choosing
            || self.player.state().still_image
        {
            return;
        }
        self.cancel_speed(cx);
        self.cancel_preview(cx);
        let tracks = self.player.state().audio;
        let count = tracks.map_or(0, |track| track.count);
        let panel = Rc::new(Panel {
            id,
            tracks,
            prior: window
                .focused(cx)
                .unwrap_or_else(|| self.audio_controls.settings.clone()),
            handles: (0..count + 5).map(|_| cx.focus_handle()).collect(),
            scroll: ScrollHandle::new(),
        });
        window.focus(&panel.handles[0], cx);
        self.message = None;
        self.audio_controls.panel = Some(panel);
        cx.notify();
    }

    pub(in crate::ui) fn check_audio_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &self.audio_controls.panel
            && panel.tracks.map(|t| t.revision) != self.player.state().audio.map(|t| t.revision)
        {
            self.audio_controls.dismiss(window, cx);
        }
    }

    pub(super) fn audio_panel_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = &self.audio_controls.panel else {
            return;
        };
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => self.audio_controls.dismiss(window, cx),
            "tab" | "up" | "down" => {
                let len = panel.handles.len();
                let current = panel
                    .handles
                    .iter()
                    .position(|h| h.is_focused(window))
                    .unwrap_or(0);
                let reverse = key.key == "up" || (key.key == "tab" && key.modifiers.shift);
                let next = (current + if reverse { len - 1 } else { 1 }) % len;
                if next > 0 && next <= panel.tracks.map_or(0, |t| t.count) {
                    panel.scroll.scroll_to_item(next - 1);
                }
                window.focus(&panel.handles[next], cx);
            }
            // GPUI activates the focused command button on key-up.
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    pub(super) fn audio_overlay(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let panel = self.audio_controls.panel.as_ref()?;
        let state = self.player.state();
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let count = panel.tracks.map_or(0, |track| track.count);
        let make_button = |index: usize, item: Item, label: String, selected: bool| {
            let live = panel.clone();
            command_button(
                format!("audio-option-{index}"),
                label,
                &panel.handles[index],
                cx,
                move |view, window, cx| {
                    if view.player.is_current(live.id)
                        && view
                            .audio_controls
                            .panel
                            .as_ref()
                            .is_some_and(|p| Rc::ptr_eq(p, &live))
                    {
                        view.audio_item(item, window, cx);
                    }
                },
            )
            .when(matches!(item, Item::Track(_) | Item::Boost), |el| {
                el.aria_selected(selected)
            })
        };
        let boost = if state.volume_boost {
            "关闭音量增益（上限 100%）"
        } else {
            "开启音量增益（上限 200%）"
        };
        let boost_button = make_button(0, Item::Boost, boost.into(), state.volume_boost)
            .w_full()
            .min_h(t.row_h + px(6.))
            .flex_none()
            .px(px(10.))
            .py(px(6.))
            .rounded(t.r_sm)
            .bg(if state.volume_boost { t.selected } else { t.bg })
            .border_1()
            .border_color(if state.volume_boost { t.accent } else { t.line })
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(t.sp_2)
            .text_size(t.text_md)
            .text_color(if state.volume_boost { t.accent } else { t.text })
            .hover(move |s| s.bg(t.hover))
            .focus_visible(move |s| s.border_color(t.accent))
            .child(
                kit::hstack(8.)
                    .flex_1()
                    .min_w_0()
                    .child(kit::icons::render(
                        Glyph::Volume,
                        IconSize::Sm,
                        if state.volume_boost {
                            t.accent
                        } else {
                            t.text_dim
                        },
                        t,
                    ))
                    .child(kit::ellipsis_text(boost)),
            )
            .child(kit::toggle_indicator(state.volume_boost, false, t));

        let delay_text = delay_label(state.audio_delay_ms);
        let delay_caption = format!("音画同步 {delay_text}");
        let sync_step_btn = |index: usize, item: Item, label: &'static str| {
            kit::style_button(
                make_button(index, item, label.into(), false),
                ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Sm),
                t,
            )
            .flex_1()
            .child(label)
        };
        let close_btn = kit::style_button(
            make_button(count + 4, Item::Close, "关闭".into(), false),
            ButtonStyle::new(ButtonVariant::Secondary, ButtonSize::Md),
            t,
        )
        .child("关闭");

        let body = div()
            .w_full()
            .p(px(14.))
            .flex()
            .flex_col()
            .gap(t.sp_3)
            .child(boost_button)
            .child(
                kit::vstack(6.)
                    .w_full()
                    .child(kit::section_header(
                        a.label("音轨", "Audio Tracks"),
                        Some(
                            kit::badge(format!("{count}"), BadgeTone::Neutral, t)
                                .into_any_element(),
                        ),
                        t,
                    ))
                    .child(
                        div()
                            .w_full()
                            .p(t.sp_1)
                            .rounded(t.r_sm)
                            .bg(t.bg)
                            .border_1()
                            .border_color(t.line)
                            .when_some(panel.tracks, |d, track| {
                                d.child(
                                    div()
                                        .id("audio-choices")
                                        .max_h(px(116.))
                                        .overflow_y_scroll()
                                        .track_scroll(&panel.scroll)
                                        .flex()
                                        .flex_col()
                                        .gap(px(2.))
                                        .children((1..=track.count).map(|ordinal| {
                                            let choice = AudioTrack { ordinal, ..track };
                                            let selected = state.audio == Some(choice);
                                            let label = if selected {
                                                format!("音轨 {ordinal}（已选中）")
                                            } else {
                                                format!("音轨 {ordinal}")
                                            };
                                            make_button(
                                                ordinal,
                                                Item::Track(choice),
                                                label.clone(),
                                                selected,
                                            )
                                            .w_full()
                                            .h(t.row_h)
                                            .flex_none()
                                            .px(px(8.))
                                            .rounded(t.r_sm)
                                            .border_1()
                                            .border_color(rgba(0))
                                            .cursor_pointer()
                                            .flex()
                                            .items_center()
                                            .justify_between()
                                            .gap(t.sp_2)
                                            .when(selected, |row| row.bg(t.selected))
                                            .text_size(t.text_md)
                                            .text_color(if selected { t.accent } else { t.text })
                                            .hover(move |s| s.bg(t.hover))
                                            .focus_visible(move |s| s.border_color(t.accent))
                                            .child(
                                                kit::hstack(6.)
                                                    .flex_1()
                                                    .min_w_0()
                                                    .when(selected, |row| {
                                                        row.child(
                                                            div()
                                                                .flex_none()
                                                                .w(px(2.))
                                                                .h(px(14.))
                                                                .bg(t.accent),
                                                        )
                                                    })
                                                    .child(kit::ellipsis_text(label)),
                                            )
                                            .when(
                                                selected,
                                                |row| {
                                                    row.child(kit::icons::render(
                                                        Glyph::Check,
                                                        IconSize::Sm,
                                                        t.accent,
                                                        t,
                                                    ))
                                                },
                                            )
                                        })),
                                )
                            })
                            .when(count == 0, |d| {
                                d.child(
                                    div()
                                        .px(px(8.))
                                        .py(px(6.))
                                        .text_size(t.text_sm)
                                        .text_color(t.text_dim)
                                        .child("当前媒体没有音轨"),
                                )
                            }),
                    ),
            )
            .child(
                kit::vstack(6.)
                    .w_full()
                    .child(kit::section_header(
                        a.label("音画同步", "Audio Sync"),
                        Some(kit::keycap("Alt+Z / X", t).into_any_element()),
                        t,
                    ))
                    .child(
                        kit::inset_card(8., t)
                            .child(
                                div()
                                    .id("audio-delay")
                                    .role(Role::Status)
                                    .aria_label(delay_caption.clone())
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .font_family(a.mono())
                                    .text_size(t.text_md)
                                    .text_color(if state.audio_delay_ms != 0 {
                                        t.accent
                                    } else {
                                        t.text_muted
                                    })
                                    .child(delay_caption),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .items_center()
                                    .gap(t.sp_1)
                                    .child(sync_step_btn(count + 1, Item::Earlier, "提前 50 ms"))
                                    .child(sync_step_btn(count + 2, Item::Reset, "归零"))
                                    .child(sync_step_btn(count + 3, Item::Later, "延后 50 ms")),
                            ),
                    ),
            )
            .when_some(self.message, |el, message| {
                el.child(kit::status_banner(
                    "audio-feedback",
                    message,
                    BannerTone::Accent,
                    t,
                ))
            });

        let card = kit::modal_card(&panel.handles[0], "音轨与音画同步", 340., 480., false, t)
            .text_color(t.text)
            .child(kit::modal_header(
                "音轨与音画同步",
                Some(format!("{}%", state.volume).into()),
                None,
                t,
            ))
            .child(body)
            .child(kit::modal_footer(t).child(close_btn));

        Some(kit::modal_backdrop("audio-modal-backdrop", px(0.), t).child(card))
    }
}

// Retain fine adjustment below unity across the first seven tenths of
// the boosted slider. Accessibility always exchanges absolute percentages.
pub(super) fn volume_fraction(level: u8, limit: u8) -> f32 {
    let level = f32::from(level.min(limit));
    if limit <= 100 {
        level / 100.
    } else if level <= 100. {
        0.7 * level / 100.
    } else {
        0.7 + 0.3 * (level - 100.) / f32::from(limit - 100)
    }
}

pub(super) fn volume_at(fraction: f32, limit: u8) -> u8 {
    let f = fraction.clamp(0., 1.);
    let level = if limit <= 100 {
        100. * f
    } else if f <= 0.7 {
        100. * f / 0.7
    } else {
        100. + f32::from(limit - 100) * (f - 0.7) / 0.3
    };
    (level.round() as u8).min(limit)
}

/// Number of lit bars (`0..=10`) for the segmented dock volume meter.
pub(super) fn volume_filled_bars(level: u8, muted: bool, limit: u8) -> usize {
    if muted || level == 0 {
        return 0;
    }
    let ratio = volume_fraction(level, limit);
    ((f64::from(ratio) * VOLUME_BAR_COUNT as f64) - 1e-9)
        .ceil()
        .clamp(0.0, VOLUME_BAR_COUNT as f64) as usize
}

/// Returns `true` for bars `8..=10` (0-based indices `7..10`) when 200% boost is enabled.
pub(super) const fn is_boost_zone_bar(bar_index: usize, limit: u8) -> bool {
    limit > 100 && bar_index >= VOLUME_BOOST_NORMAL_BARS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_delay_steps_repeat_and_the_reset_shortcut_is_exact() {
        assert_eq!(shortcut("z", false, true), Some(Item::Earlier));
        assert_eq!(shortcut("x", false, true), Some(Item::Later));
        assert_eq!(shortcut("z", true, false), Some(Item::Reset));
        assert_eq!(shortcut("z", true, true), None);
        assert_eq!(shortcut("x", true, false), None);
        assert_eq!(delay_label(50), "+0.05s");
        assert_eq!(delay_label(-15), "-0.015s");
    }

    #[test]
    fn the_boosted_slider_keeps_unity_at_seven_tenths() {
        assert_eq!(volume_at(0.7, 100), 70);
        assert_eq!(volume_at(0.7, 200), 100);
        assert_eq!(volume_at(0.85, 200), 150);
        for limit in [100, 200] {
            for level in 0..=limit {
                assert_eq!(volume_at(volume_fraction(level, limit), limit), level);
            }
        }
    }

    #[test]
    fn segmented_volume_meter_lights_bars_and_boost_zone_faithfully() {
        assert_eq!(volume_filled_bars(0, false, 100), 0);
        assert_eq!(volume_filled_bars(100, true, 100), 0);
        assert_eq!(volume_filled_bars(50, false, 100), 5);
        assert_eq!(volume_filled_bars(100, false, 100), 10);
        for bar in 0..VOLUME_BAR_COUNT {
            assert!(!is_boost_zone_bar(bar, 100));
            assert_eq!(is_boost_zone_bar(bar, 200), bar >= VOLUME_BOOST_NORMAL_BARS);
        }
        assert_eq!(volume_filled_bars(0, false, 200), 0);
        assert_eq!(volume_filled_bars(100, false, 200), 7);
        assert_eq!(volume_filled_bars(105, false, 200), 8);
        assert_eq!(volume_filled_bars(150, false, 200), 9);
        assert_eq!(volume_filled_bars(200, false, 200), 10);
        assert_eq!(volume_filled_bars(180, true, 200), 0);
    }
}
