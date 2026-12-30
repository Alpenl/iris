//! Keep chapter & A-B loop navigation load-local. The confirmed interval is
//! independent of the most recent key press, pointer preview or pending seek.
use super::{Desktop, command_button, time_label};
use crate::ui::kit::{self, Appearance, Glyph, IconSize};
use gpui::{Context, FocusHandle, KeyDownEvent, Window, div, prelude::*, px};
use iris_app::{AbLoop, Action, Chapter, LoadId, Phase, Player, State};

fn shortcut(key: &str, shift: bool, control: bool, alt: bool) -> Option<Action> {
    match (key, shift, control, alt) {
        // macOS GPUI reports a shifted punctuation character without Shift.
        ("[", true, false, false) | ("{", _, false, false) => Some(Action::PrevChapter),
        ("]", true, false, false) | ("}", _, false, false) => Some(Action::NextChapter),
        ("l", true, true, false) => Some(Action::CycleAbLoop),
        ("l", true, true, true) => Some(Action::ClearAbLoop),
        _ => None,
    }
}

fn current(player: &Player, owner: LoadId) -> bool {
    player.is_current(owner)
        && matches!(
            player.phase(),
            Phase::Playing | Phase::Paused | Phase::Ended
        )
        && !player.state().still_image
}

// Rendering the controls must not allocate command sequence numbers.
pub(super) fn disabled_reason(state: State, action: Action) -> Option<&'static str> {
    match action {
        Action::PrevChapter | Action::NextChapter if state.chapter.is_none() => {
            Some("当前媒体没有章节")
        }
        Action::NextChapter if state.chapter.is_some_and(|c| c.ordinal >= c.count) => {
            Some("已是最后一章")
        }
        Action::CycleAbLoop
            if state.duration.is_none() || (!state.can_step_frames && state.audio.is_none()) =>
        {
            Some("当前媒体不支持区间循环")
        }
        Action::ClearAbLoop if state.duration.is_none() && state.ab_loop == AbLoop::Off => {
            Some("当前没有区间循环")
        }
        _ => None,
    }
}

pub(super) fn caption(interval: AbLoop) -> String {
    match interval {
        AbLoop::Off => String::new(),
        AbLoop::Start(start) => format!("A {}", time_label(start)),
        AbLoop::Range { start, end } if start.as_secs() == end.as_secs() => format!(
            "{}.{:03}–{}.{:03}",
            time_label(start),
            start.subsec_millis(),
            time_label(end),
            end.subsec_millis(),
        ),
        AbLoop::Range { start, end } => format!("{}–{}", time_label(start), time_label(end)),
    }
}

/// What a screen reader announces, and what the menu row has room for.
pub(super) fn position_label(chapter: Chapter, a: Appearance) -> (String, String) {
    let Chapter { ordinal, count } = chapter;
    let announced = match (ordinal, a.english()) {
        (0, false) => format!("首章前，共 {count} 章"),
        (0, true) => format!("Before the first of {count} chapters"),
        (n, false) => format!("第 {n} 章，共 {count} 章"),
        (n, true) => format!("Chapter {n} of {count}"),
    };
    let shown = if ordinal == 0 {
        format!("–/{count}")
    } else {
        format!("{ordinal}/{count}")
    };
    (announced, shown)
}

#[cfg(test)]
fn endpoints(state: State) -> [Option<f32>; 2] {
    let ratio = |at: std::time::Duration| {
        let total = state.duration.filter(|d| !d.is_zero() && at <= *d)?;
        Some((at.as_secs_f64() / total.as_secs_f64()) as f32)
    };
    match state.ab_loop {
        AbLoop::Off => [None, None],
        AbLoop::Start(start) => [ratio(start), None],
        AbLoop::Range { start, end } => [ratio(start), ratio(end)],
    }
}

impl Desktop {
    fn navigate(&mut self, owner: LoadId, action: Action, cx: &mut Context<Self>) {
        if !current(&self.player, owner)
            || self.media.as_ref().is_none_or(|media| media.id() != owner)
            || (self.modal_open() && !self.more.is_open())
            || self.choosing
        {
            return;
        }
        if let Some(reason) = disabled_reason(self.player.state(), action) {
            self.message = Some(reason);
            cx.notify();
            return;
        }
        self.cancel_preview(cx);
        self.perform(action, cx);
    }

    pub(super) fn chapter_key(
        &mut self,
        owner: Option<LoadId>,
        key: &KeyDownEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let stroke = &key.keystroke;
        let mods = stroke.modifiers;
        if mods.platform
            || mods.function
            || !self.transport_shortcuts_available(window)
            || !window.is_window_active()
            || self.timeline.pressing()
        {
            return false;
        }
        let (Some(owner), Some(action)) = (
            owner,
            shortcut(&stroke.key, mods.shift, mods.control, mods.alt),
        ) else {
            return false;
        };
        if !key.is_held {
            self.navigate(owner, action, cx);
        }
        true
    }

    /// The dock names an interval only while there is one to clear.
    pub(super) fn loop_tag(
        &self,
        focus: &FocusHandle,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let owner = self.media.as_ref()?.id();
        let interval = self.player.state().ab_loop;
        if interval == AbLoop::Off || !current(&self.player, owner) {
            return None;
        }
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        let label = a.label("清除 A-B 循环", "Clear A-B loop");
        let caption = caption(interval);
        let button = command_button("ab-loop-tag", label, focus, cx, move |view, _, cx| {
            if view.player.state().ab_loop == interval {
                view.navigate(owner, Action::ClearAbLoop, cx);
            }
        })
        .aria_value(caption.clone());
        Some(
            kit::style_mono_button(button, false, false, false, t)
                .flex_none()
                .flex()
                .items_center()
                .gap(px(6.))
                .text_color(t.text)
                .tooltip(kit::tooltip_view(t, label, None))
                .child(div().whitespace_nowrap().child(caption))
                .child(kit::icons::muted(Glyph::Close, IconSize::Sm, t)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chapter_keys_accept_shifted_punctuation_and_leave_speed_and_queue_keys_alone() {
        for (key, shifted, action) in [
            ("[", true, Action::PrevChapter),
            ("{", false, Action::PrevChapter),
            ("]", true, Action::NextChapter),
            ("}", false, Action::NextChapter),
        ] {
            assert_eq!(shortcut(key, shifted, false, false), Some(action));
            assert_eq!(shortcut(key, shifted, true, false), None);
            assert_eq!(shortcut(key, shifted, false, true), None);
        }
        for key in ["[", "]", "l", "pageup", "pagedown"] {
            assert_eq!(shortcut(key, false, false, false), None);
        }
        assert_eq!(shortcut("l", true, false, false), None);
        assert_eq!(shortcut("l", false, true, false), None);
        assert_eq!(shortcut("l", true, true, false), Some(Action::CycleAbLoop));
        assert_eq!(shortcut("l", true, true, true), Some(Action::ClearAbLoop));
    }

    #[test]
    fn the_loop_caption_announces_observed_hours_and_short_intervals() {
        let t = std::time::Duration::from_secs;
        let ms = std::time::Duration::from_millis;
        for (state, expected) in [
            (AbLoop::Start(t(3730)), "A 1:02:10"),
            (
                AbLoop::Range {
                    start: t(3730),
                    end: t(3800),
                },
                "1:02:10–1:03:20",
            ),
            (
                AbLoop::Range {
                    start: ms(3100),
                    end: ms(3450),
                },
                "00:03.100–00:03.450",
            ),
        ] {
            assert_eq!(caption(state), expected);
        }
    }

    #[test]
    fn the_position_before_the_first_chapter_is_not_numbered() {
        let zh = Appearance::default();
        let at = |ordinal| position_label(Chapter { ordinal, count: 3 }, zh);
        assert_eq!(at(0), ("首章前，共 3 章".into(), "–/3".into()));
        assert_eq!(at(2), ("第 2 章，共 3 章".into(), "2/3".into()));
    }

    #[test]
    fn control_availability_matches_the_session_at_chapter_and_media_boundaries() {
        let mut player = Player::default();
        let id = player.open("chapters.mkv".into()).unwrap().id();
        let t = std::time::Duration::from_secs;
        let timed = State {
            duration: Some(t(10)),
            can_step_frames: true,
            ..State::default()
        };
        for state in [
            State::default(),
            State {
                can_step_frames: false,
                ..timed
            },
            State {
                ab_loop: AbLoop::Start(t(2)),
                ..State::default()
            },
            State {
                chapter: Some(iris_app::Chapter {
                    ordinal: 0,
                    count: 2,
                }),
                ..timed
            },
            State {
                chapter: Some(iris_app::Chapter {
                    ordinal: 2,
                    count: 2,
                }),
                ..timed
            },
        ] {
            assert!(player.observe(id, state));
            for action in [
                Action::PrevChapter,
                Action::NextChapter,
                Action::CycleAbLoop,
                Action::ClearAbLoop,
            ] {
                assert_eq!(
                    disabled_reason(player.state(), action).is_none(),
                    player.command(action).is_some(),
                    "{state:?} {action:?}"
                );
            }
        }
    }

    #[test]
    fn endpoint_ticks_follow_the_confirmed_duration_even_at_exact_edges() {
        let t = std::time::Duration::from_secs;
        let mut state = State {
            duration: Some(t(8)),
            ..Default::default()
        };
        assert_eq!(endpoints(state), [None, None]);
        state.ab_loop = AbLoop::Start(t(2));
        assert_eq!(endpoints(state), [Some(0.25), None]);
        state.ab_loop = AbLoop::Range {
            start: t(0),
            end: t(8),
        };
        assert_eq!(endpoints(state), [Some(0.), Some(1.)]);
        state.duration = None;
        assert_eq!(endpoints(state), [None, None]);
        state.duration = Some(t(0));
        assert_eq!(endpoints(state), [None, None]);
    }

    #[test]
    fn a_retained_control_cannot_act_on_a_sibling_or_a_reopened_file() {
        let mut player = Player::default();
        let id = player.open("same.mkv".into()).unwrap().id();
        assert!(!current(&player, id));
        assert!(player.observe(id, iris_app::State::default()));
        assert!(current(&player, id));
        let mut sibling = Player::default();
        let other = sibling.open("same.mkv".into()).unwrap().id();
        assert!(sibling.observe(other, iris_app::State::default()));
        assert!(!current(&sibling, id));
        let replacement = player.open("same.mkv".into()).unwrap().id();
        assert!(player.observe(replacement, iris_app::State::default()));
        assert!(!current(&player, id));
        assert!(player.observe(
            replacement,
            iris_app::State {
                still_image: true,
                ..Default::default()
            }
        ));
        assert!(!current(&player, replacement));
        assert!(player.close());
        assert!(!current(&player, replacement));
    }
}
