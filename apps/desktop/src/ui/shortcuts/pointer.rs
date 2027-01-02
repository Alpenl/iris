//! Only the rendered media stage owns these events. A release never borrows
//! a press from another item, and an unassigned event remains with GPUI.
use super::Desktop;
use gpui::{
    Context, Div, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, NavigationDirection,
    Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource, TouchPhase, Window, prelude::*,
};
use iris_app::{
    LoadId,
    shortcuts::{Command, Content, Gesture, GestureAction, Keymap},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Target {
    owner: LoadId,
    content: Content,
}

#[derive(Default)]
pub(super) struct Pointer {
    press: Option<Press>,
    first: Option<Target>,
    deferred: Option<gpui::Task<()>>,
    scroll: Option<Scroll>,
}

struct Press {
    target: Target,
    position: Point<Pixels>,
    button: MouseButton,
    gesture: Gesture,
    action: GestureAction,
    first: bool,
}

struct Scroll {
    target: Target,
    gesture: Gesture,
    action: GestureAction,
    delta: f32,
}

impl Press {
    fn close(&self, position: Point<Pixels>) -> bool {
        near(self.position, position)
    }
}

fn near(a: Point<Pixels>, b: Point<Pixels>) -> bool {
    f32::from(a.x - b.x).hypot(f32::from(a.y - b.y)) <= 5.
}

impl Pointer {
    fn down(&mut self, target: Target, map: &Keymap, event: &MouseDownEvent) {
        let first = self.first.take();
        *self = Self::default();
        if event.first_mouse || event.modifiers.modified() {
            return;
        }
        let (gesture, first) = match event.button {
            MouseButton::Left if event.click_count == 1 => {
                if map.gesture(target.content, Gesture::DoubleClick).is_some() {
                    (Gesture::DoubleClick, true)
                } else {
                    (Gesture::Click, false)
                }
            }
            MouseButton::Left if event.click_count == 2 && first == Some(target) => {
                (Gesture::DoubleClick, false)
            }
            MouseButton::Middle => (Gesture::Middle, false),
            MouseButton::Navigate(_) => (Gesture::SideButtons, false),
            _ => return,
        };
        if let Some(action) = map.gesture(target.content, gesture) {
            self.press = Some(Press {
                target,
                position: event.position,
                button: event.button,
                gesture,
                action,
                first,
            });
        }
    }

    fn moved(&mut self, event: &MouseMoveEvent) {
        if self
            .press
            .as_ref()
            .is_some_and(|press| event.modifiers.modified() || !press.close(event.position))
        {
            self.press = None;
        }
    }

    fn up(&mut self, target: Target, map: &Keymap, event: &MouseUpEvent) -> Option<Command> {
        let press = self.press.take()?;
        if press.target != target
            || event.button != press.button
            || event.modifiers.modified()
            || !press.close(event.position)
            || map.gesture(target.content, press.gesture) != Some(press.action)
        {
            return None;
        }
        if press.first {
            self.first = Some(target);
            return None;
        }
        let forward = event.button == MouseButton::Navigate(NavigationDirection::Forward);
        Some(press.action.command(forward))
    }

    fn single(&mut self, target: Target, map: &Keymap) -> Option<Command> {
        if self.first.take() != Some(target) {
            return None;
        }
        map.gesture(target.content, Gesture::Click)
            .map(|action| action.command(false))
    }

    fn wheel(&mut self, target: Target, map: &Keymap, event: &ScrollEvent) -> Option<Command> {
        let previous = self.scroll.take();
        self.press = None;
        self.first = None;
        self.deferred = None;
        if event.source != ScrollSource::Pointer
            || event.touch_phase == TouchPhase::Cancelled
            || event.alt
            || event.function
        {
            return None;
        }
        let gesture = map
            .host()
            .wheel_gesture(event.control, event.platform, event.shift)?;
        let action = map.gesture(target.content, gesture)?;
        let (x, y) = match event.delta {
            ScrollDelta::Lines(point) => (point.x, point.y),
            ScrollDelta::Pixels(point) => (f32::from(point.x), f32::from(point.y)),
        };
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        // Windows and Wayland turn Shift + vertical wheel into an X delta.
        let delta = if event.shift && y == 0. {
            x
        } else if x == 0. || y.abs() > x.abs() {
            y
        } else {
            return None;
        };
        // Wheel notches have no start/end pair. Never convert a stream of
        // high-resolution trackpad events into one media step per pixel.
        if matches!(event.delta, ScrollDelta::Lines(_)) {
            return (event.touch_phase == TouchPhase::Moved && delta != 0.)
                .then(|| action.command(delta > 0.));
        }
        if event.touch_phase == TouchPhase::Started {
            self.scroll = Some(Scroll {
                target,
                gesture,
                action,
                delta,
            });
            return None;
        }
        let mut scroll = previous?;
        if scroll.target != target || scroll.gesture != gesture || scroll.action != action {
            return None;
        }
        scroll.delta += delta;
        if !scroll.delta.is_finite() {
            return None;
        }
        if event.touch_phase == TouchPhase::Ended {
            return (scroll.delta.abs() >= 24.).then(|| action.command(scroll.delta > 0.));
        }
        self.scroll = Some(scroll);
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StagePointerMode {
    /// Configurable mouse gestures are all unbound, yet the stage still keeps
    /// its standard right-click context menu.
    ContextMenuOnly,
    /// Both configurable mouse gestures and the stage right-click context menu
    /// are active.
    GesturesAndContextMenu,
}

fn stage_pointer_mode(map: &Keymap, content: Content) -> StagePointerMode {
    if Gesture::ALL
        .iter()
        .any(|&slot| map.gesture(content, slot).is_some())
    {
        StagePointerMode::GesturesAndContextMenu
    } else {
        StagePointerMode::ContextMenuOnly
    }
}

fn opens_stage_menu(event: &MouseUpEvent) -> bool {
    event.button == MouseButton::Right && !event.modifiers.modified()
}

impl Desktop {
    fn stage_active(&self, target: Target, window: &Window) -> bool {
        window.is_window_active()
            && !window.has_active_prompt()
            && !self.modal_open()
            && !self.choosing
            && !self.gallery.focused(window)
            && self.command_owner() == Some(target.owner)
            && self.shortcut_content() == target.content
            && (target.content != Content::Image || self.photo_current(target.owner))
    }

    fn stage_command(
        &mut self,
        target: Target,
        command: Option<Command>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(command) = command
            && self.execute_command(command, Some(target.owner), window, cx)
        {
            window.prevent_default();
            cx.stop_propagation();
        }
    }

    pub(in crate::ui) fn stage_gestures(&self, stage: Div, cx: &Context<Self>) -> Div {
        let Some(owner) = self.command_owner() else {
            return stage;
        };
        let content = self.shortcut_content();
        let target = Target { owner, content };
        let mode = stage_pointer_mode(&self.keymap, content);
        // The macOS native video plane has an occluding GPUI sibling. Put
        // the listener above it, without covering photo drags or lyric rows.
        if content == Content::Image || self.show_lyrics() {
            Self::listen_for_gestures(stage, target, mode, cx)
        } else {
            stage.child(Self::listen_for_gestures(
                gpui::div().absolute().inset_0(),
                target,
                mode,
                cx,
            ))
        }
    }

    fn listen_for_gestures(
        mut stage: Div,
        target: Target,
        mode: StagePointerMode,
        cx: &Context<Self>,
    ) -> Div {
        let has_gestures = mode == StagePointerMode::GesturesAndContextMenu;
        if has_gestures {
            stage = stage
                .on_any_mouse_down(cx.listener(move |view, event: &MouseDownEvent, window, _| {
                    if view.stage_active(target, window)
                        && !(view.show_lyrics() && event.button == MouseButton::Left)
                    {
                        view.shortcut_keys.pointer.down(target, &view.keymap, event);
                    } else {
                        view.shortcut_keys.pointer = Pointer::default();
                    }
                }))
                .on_mouse_down_out(
                    cx.listener(|view, _, _, _| view.shortcut_keys.pointer = Pointer::default()),
                )
                .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, _| {
                    view.shortcut_keys.pointer.moved(event);
                }));
            for button in [
                MouseButton::Left,
                MouseButton::Middle,
                MouseButton::Navigate(NavigationDirection::Back),
                MouseButton::Navigate(NavigationDirection::Forward),
            ] {
                stage = stage.on_mouse_up_out(
                    button,
                    cx.listener(|view, _, _, _| view.shortcut_keys.pointer = Pointer::default()),
                );
            }
        }
        stage.interactivity().on_any_mouse_up(cx.listener(
            move |view, event: &MouseUpEvent, window, cx| {
                if opens_stage_menu(event) && view.stage_active(target, window) {
                    view.shortcut_keys.pointer = Pointer::default();
                    view.open_stage_menu(event.position, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if !has_gestures {
                    return;
                }
                if view.stage_active(target, window)
                    && !(view.show_lyrics() && event.button == MouseButton::Left)
                {
                    let command = view.shortcut_keys.pointer.up(target, &view.keymap, event);
                    if view.shortcut_keys.pointer.first == Some(target)
                        && view.shortcut_keys.pointer.deferred.is_none()
                    {
                        // The second press, drag to another owner, key input, loss of
                        // focus or a menu change drops the sole pending task. Recheck
                        // the actual stage before dispatch, outside the mouse event.
                        let delay = cx
                            .background_executor()
                            .timer(crate::platform::double_click_interval());
                        view.shortcut_keys.pointer.deferred =
                            Some(cx.spawn_in(window, async move |weak, cx| {
                                delay.await;
                                let _ = weak.update_in(cx, |view, window, cx| {
                                    let command =
                                        view.shortcut_keys.pointer.single(target, &view.keymap);
                                    if let Some(command) = command
                                        && view.stage_active(target, window)
                                        && !view.show_lyrics()
                                    {
                                        view.execute_command(
                                            command,
                                            Some(target.owner),
                                            window,
                                            cx,
                                        );
                                    }
                                });
                            }));
                    }
                    view.stage_command(target, command, window, cx);
                } else {
                    view.shortcut_keys.pointer = Pointer::default();
                }
            },
        ));
        if has_gestures && matches!(target.content, Content::Video | Content::Audio) {
            stage = stage.on_scroll(cx.listener(move |view, event: &ScrollEvent, window, cx| {
                if view.stage_active(target, window) && !view.show_lyrics() {
                    let command = view
                        .shortcut_keys
                        .pointer
                        .wheel(target, &view.keymap, event);
                    view.stage_command(target, command, window, cx);
                } else {
                    view.shortcut_keys.pointer = Pointer::default();
                }
            }));
        }
        stage
    }
}

#[cfg(test)]
mod tests;
