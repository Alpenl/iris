//! A load-local audio menu. Reopening allocates new button identities so a
//! retained accessibility action cannot select a row in a replacement list.
use super::{ACCENT, Desktop, HOVER, LINE, SECONDARY, TEXT, command_button};
use gpui::{
    Context, FocusHandle, KeyDownEvent, Role, ScrollHandle, Window, div, prelude::*, px, rgb, rgba,
};
use iris_app::{Action, AudioTrack, LoadId};
use std::rc::Rc;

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
        let count = panel.tracks.map_or(0, |t| t.count);
        let button = |index: usize, item: Item, label: String, selected: bool| {
            let live = panel.clone();
            command_button(
                format!("audio-option-{index}"),
                label.clone(),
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
            .h(px(28.))
            .flex_none()
            .px(px(8.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(rgba(0))
            .cursor_pointer()
            .text_color(rgb(if selected { ACCENT } else { TEXT }))
            .hover(|s| s.bg(rgb(HOVER)))
            .focus_visible(|s| s.border_color(rgb(ACCENT)))
            .child(label)
        };
        let boost = if state.volume_boost {
            "关闭音量增益（上限 100%）"
        } else {
            "开启音量增益（上限 200%）"
        };
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(0x00000066))
                .child(
                    div()
                        .id(&panel.handles[0])
                        .role(Role::Dialog)
                        .a11y_synthetic_children(|tree| tree.parent_node().set_modal())
                        .aria_label("音轨与音画同步")
                        .flex()
                        .flex_col()
                        .w(px(300.))
                        .p(px(12.))
                        .gap(px(4.))
                        .border_1()
                        .border_color(rgb(LINE))
                        .bg(rgb(0x191a1d))
                        .child(button(0, Item::Boost, boost.into(), state.volume_boost))
                        .when_some(panel.tracks, |d, track| {
                            d.child(
                                div()
                                    .id("audio-choices")
                                    .max_h(px(84.))
                                    .overflow_y_scroll()
                                    .track_scroll(&panel.scroll)
                                    .flex()
                                    .flex_col()
                                    .children((1..=track.count).map(|ordinal| {
                                        let choice = AudioTrack { ordinal, ..track };
                                        let selected = state.audio == Some(choice);
                                        let label = if selected {
                                            format!("音轨 {ordinal}（已选中）")
                                        } else {
                                            format!("音轨 {ordinal}")
                                        };
                                        button(ordinal, Item::Track(choice), label, selected)
                                    })),
                            )
                        })
                        .when(count == 0, |d| d.child("当前媒体没有音轨"))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_center()
                                .id("audio-delay")
                                .role(Role::Status)
                                .text_color(rgb(SECONDARY))
                                .aria_label(format!(
                                    "音画同步 {}",
                                    delay_label(state.audio_delay_ms)
                                ))
                                .child(format!("音画同步 {}", delay_label(state.audio_delay_ms))),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .child(button(count + 1, Item::Earlier, "提前 50 ms".into(), false))
                                .child(button(count + 2, Item::Reset, "归零".into(), false))
                                .child(button(count + 3, Item::Later, "延后 50 ms".into(), false)),
                        )
                        .when_some(self.message, |el, message| {
                            el.child(
                                div()
                                    .id("audio-feedback")
                                    .role(Role::Status)
                                    .aria_label(message)
                                    .text_color(rgb(SECONDARY))
                                    .child(message),
                            )
                        })
                        .child(button(count + 4, Item::Close, "关闭".into(), false)),
                ),
        )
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
}
