//! Keep chapter & A-B loop navigation load-local. The confirmed interval is
//! independent of the most recent key press, pointer preview or pending seek.
use super::{Desktop, command_button, time_label};
use crate::ui::kit::{self, Glyph, IconSize};
use gpui::{Context, KeyDownEvent, Role, Window, div, prelude::*, px, rgba};
use iris_app::{AbLoop, Action, LoadId, Phase, Player, State, shortcuts::Command};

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
fn disabled_reason(state: State, action: Action) -> Option<&'static str> {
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

fn caption(interval: AbLoop, compact: bool) -> String {
    match interval {
        AbLoop::Off => "A-B 未设".into(),
        AbLoop::Start(_) if compact => "A 已设".into(),
        AbLoop::Start(start) => format!("A {}", time_label(start)),
        AbLoop::Range { .. } if compact => "A-B 循环".into(),
        AbLoop::Range { start, end } if start.as_secs() == end.as_secs() => format!(
            "A-B {}.{:03}–{}.{:03}",
            time_label(start),
            start.subsec_millis(),
            time_label(end),
            end.subsec_millis(),
        ),
        AbLoop::Range { start, end } => format!("A-B {}–{}", time_label(start), time_label(end)),
    }
}

// The original dock clears a complete range on click. The mark shortcut
// remains available for adjusting the closer of the two endpoints.
fn primary(interval: AbLoop) -> Action {
    match interval {
        AbLoop::Range { .. } => Action::ClearAbLoop,
        _ => Action::CycleAbLoop,
    }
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
            || self.modal_open()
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

    pub(super) fn chapter_bar(
        &self,
        compact: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let owner = self.media.as_ref()?.id();
        let state = self.player.state();
        if !current(&self.player, owner)
            || (state.chapter.is_none() && state.duration.is_none() && state.ab_loop == AbLoop::Off)
        {
            return None;
        }
        let a = self.workspace_appearance(cx);
        let t = a.tokens();
        // The load-local transport key survives redraws and changes on reopen.
        let handles =
            window.use_keyed_state::<[gpui::FocusHandle; 3]>(&self.speed_focus, cx, |_, cx| {
                std::array::from_fn(|_| cx.focus_handle().tab_index(3))
            });
        let handles = handles.read(cx);
        let button = |index: usize, action: Action, id: &'static str, name: &'static str| {
            let reason = disabled_reason(state, action);
            let command = match action {
                Action::PrevChapter => Some(Command::PrevChapter),
                Action::NextChapter => Some(Command::NextChapter),
                Action::CycleAbLoop => Some(Command::CycleAbLoop),
                Action::ClearAbLoop => Some(Command::ClearAbLoop),
                _ => None,
            };
            let enabled = reason.is_none();
            let focus = handles[index].clone().tab_stop(enabled);
            let expected = matches!(action, Action::CycleAbLoop | Action::ClearAbLoop)
                .then_some(state.ab_loop);
            command_button(id, name, &focus, cx, move |view, _, cx| {
                if enabled && expected.is_none_or(|before| view.player.state().ab_loop == before) {
                    view.navigate(owner, action, cx);
                }
            })
            .when_some(command.filter(|_| enabled), |v, command| {
                self.with_shortcut_hint(v, command)
            })
            .h(t.control_h_sm)
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(t.r_sm)
            .border_1()
            .border_color(rgba(0))
            .when(enabled, |v| {
                v.cursor_pointer()
                    .hover(move |s| s.bg(t.hover).text_color(t.text))
                    .active(move |s| s.bg(t.selected))
            })
            .when_some(reason, |v, reason| {
                v.opacity(0.45)
                    .cursor_default()
                    .text_color(t.text_faint)
                    .aria_description(reason)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .focus_visible(move |v| v.border_color(t.accent))
        };
        let bar = div()
            .id("chapter-controls")
            .role(Role::Group)
            .aria_label("章节与区间循环")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(if compact { 2. } else { 4. }))
            // The focused child already owns Space and clicks on key-up.
            .on_key_down(|key, _, cx| {
                if key.keystroke.key == "space" {
                    cx.stop_propagation();
                }
            })
            .when_some(state.chapter, |v, chapter| {
                let n = chapter.ordinal;
                let count = chapter.count;
                let (label, visible) = if n == 0 {
                    (format!("首章前，共 {count} 章"), format!("–/{count}"))
                } else {
                    (format!("第 {n} 章，共 {count} 章"), format!("{n}/{count}"))
                };
                let prev_enabled = disabled_reason(state, Action::PrevChapter).is_none();
                let next_enabled = disabled_reason(state, Action::NextChapter).is_none();
                let previous = button(0, Action::PrevChapter, "prev-chapter", "上一章节")
                    .w(t.control_h_sm)
                    .text_color(if prev_enabled {
                        t.text_dim
                    } else {
                        t.text_faint
                    })
                    .child(kit::icons::render(
                        Glyph::Prev,
                        IconSize::Sm,
                        if prev_enabled {
                            t.text_dim
                        } else {
                            t.text_faint
                        },
                        t,
                    ));
                let next = button(1, Action::NextChapter, "next-chapter", "下一章节")
                    .w(t.control_h_sm)
                    .text_color(if next_enabled {
                        t.text_dim
                    } else {
                        t.text_faint
                    })
                    .child(kit::icons::render(
                        Glyph::Next,
                        IconSize::Sm,
                        if next_enabled {
                            t.text_dim
                        } else {
                            t.text_faint
                        },
                        t,
                    ));
                let position = div()
                    .id("chapter-position")
                    .accessibility_id("chapter-position")
                    .role(Role::Status)
                    .aria_label(label)
                    .flex_none()
                    .px(px(if compact { 3. } else { 5. }))
                    .py(px(1.))
                    .rounded(t.r_sm)
                    .bg(t.surface)
                    .border_1()
                    .border_color(t.line)
                    .font_family(a.mono())
                    .text_size(t.text_xs)
                    .text_color(t.text_dim)
                    .whitespace_nowrap()
                    .child(if compact {
                        visible
                    } else {
                        format!("章节 {visible}")
                    });
                v.child(previous).child(position).child(next)
            })
            .when(
                state.duration.is_some() || state.ab_loop != AbLoop::Off,
                |v| {
                    let interval = state.ab_loop;
                    let active_loop = interval != AbLoop::Off;
                    let name = match interval {
                        AbLoop::Off => "设置 A 点",
                        AbLoop::Start(_) => "设置 B 点",
                        AbLoop::Range { .. } => "清除 A-B 循环",
                    };
                    let action = primary(interval);
                    let full = caption(interval, false);
                    let shown = if compact {
                        caption(interval, true)
                    } else {
                        full.clone()
                    };
                    let control = button(2, action, "ab-loop-action", name)
                        .aria_value(full.clone())
                        .max_w(px(if compact { 64. } else { 188. }))
                        .px(px(6.))
                        .font_family(a.mono())
                        .text_size(t.text_xs)
                        .when(active_loop, |el| {
                            el.bg(t.accent_tint)
                                .border_color(t.accent)
                                .text_color(t.accent)
                        })
                        .when(!active_loop, |el| el.text_color(t.text_dim))
                        .child(div().min_w_0().truncate().child(shown));
                    let status = div()
                        .id("ab-loop")
                        .accessibility_id("ab-loop")
                        .role(Role::Status)
                        .aria_label(format!("区间循环，{full}"))
                        .flex_none()
                        .child(control);
                    v.child(status)
                },
            );
        Some(bar)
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
    fn the_loop_caption_announces_observed_hours_and_the_button_follows_the_native_dock() {
        let t = std::time::Duration::from_secs;
        for (state, expected, compact, action) in [
            (AbLoop::Off, "A-B 未设", "A-B 未设", Action::CycleAbLoop),
            (
                AbLoop::Start(t(3730)),
                "A 1:02:10",
                "A 已设",
                Action::CycleAbLoop,
            ),
            (
                AbLoop::Range {
                    start: t(3730),
                    end: t(3800),
                },
                "A-B 1:02:10–1:03:20",
                "A-B 循环",
                Action::ClearAbLoop,
            ),
            (
                AbLoop::Range {
                    start: std::time::Duration::from_millis(3100),
                    end: std::time::Duration::from_millis(3450),
                },
                "A-B 00:03.100–00:03.450",
                "A-B 循环",
                Action::ClearAbLoop,
            ),
        ] {
            assert_eq!(caption(state, false), expected);
            assert_eq!(caption(state, true), compact);
            assert_eq!(primary(state), action);
        }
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
