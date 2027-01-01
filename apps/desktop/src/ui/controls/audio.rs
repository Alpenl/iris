//! A load-local audio menu. Reopening allocates new button identities so a
//! retained accessibility action cannot select a row in a replacement list.
use super::{Desktop, command_button, delay_label};
use crate::ui::kit::{self, Appearance, MenuLine, MenuScroll};
use gpui::{Context, FocusHandle, KeyDownEvent, SharedString, Window, div, prelude::*};
use iris_app::{Action, AudioTrack, LoadId};
use std::rc::Rc;

pub(in crate::ui) struct AudioControls {
    pub(super) mute: FocusHandle,
    pub(super) volume_hover: bool,
    /// Only the track that received the initial press may adjust this load.
    pub(in crate::ui) volume_press: Option<(LoadId, u8)>,
    pub(super) settings: FocusHandle,
    pub(in crate::ui) names: std::sync::Arc<[iris_media::TrackName]>,
    panel: Option<Rc<Panel>>,
}

struct Panel {
    id: LoadId,
    tracks: Option<AudioTrack>,
    prior: FocusHandle,
    /// In the order in which they are drawn.
    rows: Vec<(Item, FocusHandle)>,
    scroll: MenuScroll,
}

impl AudioControls {
    pub(in crate::ui) fn new(cx: &Context<Desktop>) -> Self {
        Self {
            settings: cx.focus_handle().tab_index(5).tab_stop(true),
            mute: cx.focus_handle().tab_index(4).tab_stop(true),
            volume_hover: false,
            volume_press: None,
            names: Default::default(),
            panel: None,
        }
    }

    pub(in crate::ui) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    pub(in crate::ui) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Desktop>) {
        if let Some(panel) = self.panel.take() {
            if panel.rows.iter().any(|(_, focus)| focus.is_focused(window)) {
                window.focus(&panel.prior, cx);
            }
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Track(AudioTrack),
    Reset,
    Earlier,
    Later,
    Boost,
    Output,
}

impl Item {
    fn id(self) -> SharedString {
        match self {
            Self::Track(track) => format!("audio-track-{}", track.ordinal).into(),
            Self::Reset => "audio-reset".into(),
            Self::Earlier => "audio-earlier".into(),
            Self::Later => "audio-later".into(),
            Self::Boost => "audio-boost".into(),
            Self::Output => "audio-output-settings".into(),
        }
    }
}

fn shortcut(key: &str, shift: bool, held: bool) -> Option<Item> {
    match (key, shift) {
        ("z", false) => Some(Item::Earlier),
        ("x", false) => Some(Item::Later),
        ("z", true) if !held => Some(Item::Reset),
        _ => None,
    }
}

/// A lost output device needs a decision from the user.
pub(super) fn lost_label(a: Appearance) -> &'static str {
    a.label(
        "音频输出失效，请重新选择设备",
        "Audio output lost. Choose a device",
    )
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

    fn audio_item_visible(&self, item: Item) -> bool {
        let state = self.player.state();
        match item {
            Item::Track(_) | Item::Boost => true,
            Item::Earlier | Item::Later => state.audio.is_some(),
            Item::Reset => state.audio.is_some() && state.audio_delay_ms != 0,
            Item::Output => self.output_owner().is_some(),
        }
    }

    fn audio_item(&mut self, item: Item, window: &mut Window, cx: &mut Context<Self>) {
        let action = match item {
            Item::Track(choice) => {
                self.audio_controls.dismiss(window, cx);
                Action::SelectAudio(choice)
            }
            Item::Output => {
                self.audio_controls.dismiss(window, cx);
                return self.show_output(window, cx);
            }
            Item::Boost => self.player.toggle_volume_boost(),
            Item::Earlier => self.player.adjust_audio_delay(-50),
            Item::Later => self.player.adjust_audio_delay(50),
            Item::Reset => {
                // The button goes away with the offset it clears.
                if let Some(panel) = &self.audio_controls.panel
                    && let Some((_, next)) = panel.rows.iter().find(|(row, _)| *row == Item::Later)
                {
                    window.focus(next, cx);
                }
                Action::AudioDelayMs(0)
            }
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
        self.prepare_dock_overlay(cx);
        let tracks = self.player.state().audio;
        let choices = tracks.into_iter().flat_map(|track| {
            (1..=track.count).map(move |ordinal| Item::Track(AudioTrack { ordinal, ..track }))
        });
        let rows: Vec<_> = choices
            .chain([
                Item::Reset,
                Item::Earlier,
                Item::Later,
                Item::Boost,
                Item::Output,
            ])
            .map(|item| (item, cx.focus_handle()))
            .collect();
        let current = tracks.map(Item::Track);
        let start = rows
            .iter()
            .find(|(item, _)| Some(*item) == current)
            .or_else(|| rows.iter().find(|(item, _)| self.audio_item_visible(*item)))
            .map(|(_, focus)| focus.clone());
        let prior = window
            .focused(cx)
            .unwrap_or_else(|| self.audio_controls.settings.clone());
        if let Some(start) = start {
            window.focus(&start, cx);
        }
        self.audio_controls.panel = Some(Rc::new(Panel {
            id,
            tracks,
            prior,
            rows,
            scroll: MenuScroll::default(),
        }));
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
        let Some(panel) = self.audio_controls.panel.clone() else {
            return;
        };
        let rows: Vec<_> = panel
            .rows
            .iter()
            .filter(|(item, _)| self.audio_item_visible(*item))
            .map(|(_, focus)| focus)
            .collect();
        self.dock_menu_step(
            &rows,
            event,
            |view, window, cx| view.audio_controls.dismiss(window, cx),
            window,
            cx,
        );
    }

    pub(in crate::ui) fn audio_overlay(
        &self,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let panel = self.audio_controls.panel.as_ref()?;
        let state = self.player.state();
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let focused = |items: &[Item]| {
            panel
                .rows
                .iter()
                .any(|(i, f)| items.contains(i) && f.is_focused(window))
        };
        let control = |item: Item, label: SharedString| {
            let (_, focus) = panel
                .rows
                .iter()
                .find(|(r, _)| *r == item && self.audio_item_visible(item))?;
            let live = panel.clone();
            Some(command_button(
                item.id(),
                label,
                focus,
                cx,
                move |v, w, cx| {
                    if v.player.is_current(live.id)
                        && v.audio_controls
                            .panel
                            .as_ref()
                            .is_some_and(|now| Rc::ptr_eq(now, &live))
                    {
                        v.audio_item(item, w, cx);
                    }
                },
            ))
        };
        let rule = || (false, kit::menu_divider(t).into_any_element());
        let mut lines: Vec<MenuLine> = Vec::new();

        let word = a.label("音轨", "Track");
        let names = super::track_labels(&self.audio_controls.names, word, a);
        for &(item, _) in &panel.rows {
            if let Item::Track(choice) = item {
                let label: SharedString = names
                    .get(choice.ordinal - 1)
                    .cloned()
                    .unwrap_or_else(|| format!("{word} {}", choice.ordinal))
                    .into();
                if let Some(btn) = control(item, label.clone()) {
                    let line = kit::menu_choice(btn, label, state.audio == Some(choice), t);
                    lines.push((focused(&[item]), line.into_any_element()));
                }
            }
        }
        if lines.is_empty() {
            let empty = kit::menu_group(t)
                .text_color(t.text_dim)
                .child(a.label("没有音轨", "No audio track"));
            lines.push((false, empty.into_any_element()));
        }
        lines.push(rule());

        if let Some((earlier, later)) =
            control(Item::Earlier, a.label("提前 50 ms", "50 ms earlier").into()).zip(control(
                Item::Later,
                a.label("延后 50 ms", "50 ms later").into(),
            ))
        {
            let rw = a.label("还原", "Reset");
            let reset = control(Item::Reset, rw.into()).map(|b| kit::menu_reset(b, rw, t));
            let line = kit::menu_stepper(
                "audio-delay",
                a.label("音画同步", "Audio sync"),
                delay_label(state.audio_delay_ms.into()),
                reset,
                [earlier, later],
                t,
            );
            lines.push((
                focused(&[Item::Reset, Item::Earlier, Item::Later]),
                line.into_any_element(),
            ));
        }

        let boost = if state.volume_boost {
            a.label(
                "关闭音量增益（上限 100%）",
                "Turn off volume boost (up to 100%)",
            )
        } else {
            a.label(
                "开启音量增益（上限 200%）",
                "Turn on volume boost (up to 200%)",
            )
        };
        if let Some(btn) = control(Item::Boost, boost.into()) {
            let remark = a.label("可调到 200%，声音可能失真", "Up to 200%, may distort");
            let line = kit::menu_switch(
                btn.aria_selected(state.volume_boost),
                a.label("音量增益", "Volume boost"),
                Some(remark),
                state.volume_boost,
                t,
            );
            lines.push((focused(&[Item::Boost]), line.into_any_element()));
        }

        let lost = self.output_lost();
        let device = if lost {
            Some(a.label("已失效", "Lost").to_owned())
        } else {
            self.output_device(a)
        };
        let output = a.label("输出与音效", "Output and effects");
        if let Some(btn) = control(Item::Output, output.into()) {
            lines.push(rule());
            let line = kit::menu_line(btn, t)
                .when(lost, |v| {
                    v.text_color(t.danger).aria_description(lost_label(a))
                })
                .child(div().flex_none().child(output))
                .child(div().flex_1())
                .when_some(device, |v, d| {
                    let ink = if lost { t.danger } else { t.text_dim };
                    v.when(!lost, |v| v.aria_description(d.clone()))
                        .child(kit::ellipsis_text(d).text_size(t.text_sm).text_color(ink))
                })
                .child(kit::menu_arrow(false, t));
            lines.push((focused(&[Item::Output]), line.into_any_element()));
        }

        Some(self.dock_menu(
            [
                "audio-panel",
                a.label("音轨与音画同步", "Audio tracks and sync"),
            ],
            &panel.scroll,
            lines,
            |v, w, cx| v.audio_controls.dismiss(w, cx),
            window,
            cx,
        ))
    }
}

// Retain fine adjustment below unity across the first seven tenths of
// the boosted slider. Accessibility always exchanges absolute percentages.
pub(super) fn volume_fraction(level: u8, limit: u8) -> f32 {
    if limit == 0 {
        return 0.;
    }
    let level = f32::from(level.min(limit));
    if limit <= 100 {
        level / f32::from(limit)
    } else if level <= 100. {
        0.7 * level / 100.
    } else {
        0.7 + 0.3 * (level - 100.) / f32::from(limit - 100)
    }
}

pub(super) fn volume_at(fraction: f32, limit: u8) -> u8 {
    if !fraction.is_finite() || limit == 0 {
        return 0;
    }
    let f = fraction.clamp(0., 1.);
    let level = if limit <= 100 {
        f32::from(limit) * f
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
    fn volume_mapping_guards_nan_infinity_and_zero_limit() {
        assert_eq!(volume_fraction(50, 0), 0.);
        assert_eq!(volume_at(0.5, 0), 0);
        assert_eq!(volume_at(f32::NAN, 100), 0);
        assert_eq!(volume_at(f32::NEG_INFINITY, 200), 0);
        assert_eq!(volume_at(f32::INFINITY, 200), 0);
        assert_eq!(volume_at(-0.5, 100), 0);
        assert_eq!(volume_at(1.5, 200), 200);
    }
}
