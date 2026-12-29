//! Window-local slideshow. Reuse the ordinary gallery open and its grant,
//! load, failure and first-frame checks. There is at most one pending alarm.
use super::{Desktop, Gallery, Row};
use gpui::{Context, FocusHandle, Task, Window};
use iris_app::{LoadId, Phase, QueueAction, QueueStep};
use sequence::{Outcome, Sequence, Span};
use std::time::{Duration, Instant};

mod controls;
mod sequence;

pub(super) use controls::setup_buttons;

const INTERVALS: [u64; 4] = [5, 10, 30, 3];

#[derive(Default)]
pub(super) struct Slideshow {
    span: Span,
    interval: usize,
    active: Option<Run>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Binding {
    Dispatch { automatic: bool },
    Resolving,
    Load(LoadId),
    Failed(LoadId),
}

impl Binding {
    fn load(self) -> Option<LoadId> {
        match self {
            Self::Load(id) | Self::Failed(id) => Some(id),
            Self::Dispatch { .. } | Self::Resolving => None,
        }
    }

    fn current(self, player: &iris_app::Player) -> bool {
        match self {
            Self::Load(id) => player.is_current(id),
            // Session::fail revokes the player's active load. Only that
            // exact failed slot and its own alarm may still advance.
            Self::Failed(_) => player.phase() == Phase::Failed,
            Self::Dispatch { .. } | Self::Resolving => false,
        }
    }
}

struct Run {
    sequence: Sequence,
    binding: Binding,
    input_revision: u64,
    timer: Option<Task<()>>,
    buttons: [FocusHandle; 5],
}

impl Slideshow {
    fn interval(&self) -> Duration {
        Duration::from_secs(INTERVALS[self.interval])
    }

    pub(super) fn reset_span(&mut self) {
        self.span = Span::All;
    }
}

impl Gallery {
    pub(in crate::ui) fn refresh_slideshow_buttons(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        if let Some(panel) = self.panel.as_mut() {
            if panel
                .slide_buttons
                .iter()
                .any(|button| button.is_focused(window))
            {
                window.focus(&panel.list, cx);
            }
            panel.slide_buttons = setup_buttons(cx);
        }
    }

    pub(in crate::ui) fn retire_slideshow(&mut self) {
        self.slides.active = None;
    }

    pub(in crate::ui) fn slideshow_active(&self) -> bool {
        self.slides.active.is_some()
    }

    pub(in crate::ui) fn slideshow_focused(&self, window: &Window) -> bool {
        self.slides
            .active
            .as_ref()
            .is_some_and(|run| run.buttons.iter().any(|button| button.is_focused(window)))
    }

    pub(in crate::ui) fn slideshow_loaded(&self, id: LoadId) -> bool {
        self.slides.active.as_ref().is_some_and(|run| {
            run.binding.load() == Some(id) && self.rows.target() == Some(run.sequence.slot())
        })
    }
}

impl Desktop {
    fn slideshow_live(&self, window: &Window) -> bool {
        self.gallery_enabled()
            && !self.inputs.loading_inputs()
            && self
                .gallery
                .slides
                .active
                .as_ref()
                .is_none_or(|run| self.inputs.current(run.input_revision))
            && (!self.inputs.slide_resolving() || self.gallery.slideshow_active())
            && !self.gallery_stale()
            && self.gallery.lists.view.is_none()
            && self.gallery.collection.is_none()
            && window.is_window_active()
            && window.is_visible()
    }

    // The existing resolver token is still authoritative. In addition, a
    // new input gesture must not be superseded by a late slideshow grant.
    pub(in crate::ui) fn slideshow_resolver_live(&self, window: &Window) -> bool {
        self.gallery
            .slides
            .active
            .as_ref()
            .is_none_or(|run| run.binding == Binding::Resolving && self.slideshow_live(window))
    }

    pub(in crate::ui) fn slideshow_available(&self) -> bool {
        self.gallery.slideshow_active()
            || (!self.inputs.loading_inputs()
                && !self.inputs.slide_resolving()
                && self.gallery.rows.photo_count >= 2
                && self.gallery.rows.target().is_some()
                && self.inputs.gallery_target(&self.player) == self.gallery.rows.target()
                && !self.gallery_stale()
                && self
                    .command_owner()
                    .is_some_and(|id| self.photo_current(id)))
    }

    pub(in crate::ui) fn stop_slideshow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.gallery.slideshow_focused(window);
        if let Some(run) = self.gallery.slides.active.take() {
            if run.binding == Binding::Resolving {
                self.inputs.cancel_slide_resolution();
            }
            if focused && !self.modal_open() && window.is_window_active() {
                window.focus(&self.focus, cx);
            }
            cx.notify();
        }
    }

    pub(in crate::ui) fn slideshow_command(
        &mut self,
        shuffle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.slideshow_live(window) {
            let active = self.gallery.slideshow_active();
            self.stop_slideshow(window, cx);
            return active;
        }
        if let Some(run) = self.gallery.slides.active.as_mut()
            && (!shuffle || run.sequence.shuffled())
        {
            if shuffle && !run.sequence.paused() {
                return true;
            }
            run.sequence.toggle(Instant::now());
            self.schedule_slide(window, cx);
            cx.notify();
            return true;
        }
        let Some(mut slot) = self.gallery.rows.target() else {
            return false;
        };
        // The playing photo can be hidden by a mark filter. Only an
        // explicit start may move playback to the visible selection.
        if self.gallery.marks.active() && self.gallery.rows.photo_at_slot(slot).is_none() {
            let Some(selected) = self.gallery.rows.selected() else {
                return false;
            };
            slot = selected.slot;
        }
        self.begin_slideshow(slot, shuffle, window, cx);
        true
    }

    fn begin_slideshow(
        &mut self,
        start: usize,
        shuffle: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let span = self.gallery.slides.span;
        let Some(anchor) = span.anchor(start) else {
            self.message = Some(self.appearance.label(
                "请先在图库选择终点",
                "Select the last photo in the gallery first",
            ));
            cx.notify();
            return;
        };
        let mut photos = self.inputs.gallery_photos(&self.player, anchor);
        if self.gallery.marks.active() {
            self.gallery.rows.retain_visible_photos(&mut photos);
        }
        let Some(sequence) = Sequence::new(photos, span, start, shuffle) else {
            self.message = Some(self.appearance.label(
                "请在同一目录或队列中选择至少两张照片",
                "Choose at least two photos from the same folder or queue",
            ));
            cx.notify();
            return;
        };
        let already_selected = self.gallery.rows.target() == Some(anchor)
            && self.inputs.gallery_target(&self.player) == Some(anchor);
        let current = self.command_owner().filter(|&id| {
            already_selected && (self.photo_current(id) || self.player.phase() == Phase::Opening)
        });
        if already_selected && self.player.phase() == Phase::Opening && current.is_none() {
            self.message = Some(
                self.appearance
                    .label("请等待这张照片加载完成", "Wait for this photo to load"),
            );
            cx.notify();
            return;
        }
        self.stop_slideshow(window, cx);
        self.gallery.refresh_slideshow_buttons(window, cx);
        self.gallery.slides.active = Some(Run {
            sequence,
            input_revision: self.inputs.slide_revision(),
            binding: current.map_or(Binding::Dispatch { automatic: false }, Binding::Load),
            timer: None,
            buttons: std::array::from_fn(|_| cx.focus_handle().tab_index(8).tab_stop(true)),
        });
        if let Some(id) = current {
            self.slideshow_frame(id, window, cx);
        } else {
            self.open_slide(false, window, cx);
        }
        cx.notify();
    }

    // Only the synchronous dispatch from open_slide may claim the next load.
    // A manual open elsewhere, even of the same file, ends this run.
    pub(in crate::ui) fn slideshow_dispatch(
        &mut self,
        action: &QueueAction,
        explicit_user: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let binding = match action {
            QueueAction::Open(request) => Some(Binding::Load(request.id())),
            QueueAction::Resolve(_) => Some(Binding::Resolving),
            QueueAction::Replay => None,
        };
        if let Some(binding) = binding
            && let Some(run) = self.gallery.slides.active.as_mut()
            && let Binding::Dispatch { automatic } = run.binding
        {
            run.input_revision = self.inputs.slide_revision();
            run.binding = binding;
            // A timer must not claim the user's last explicit selection or
            // redirect another window's media keys.
            explicit_user && !automatic
        } else {
            self.stop_slideshow(window, cx);
            explicit_user
        }
    }

    pub(in crate::ui) fn slideshow_granted(&mut self, id: LoadId) {
        if let Some(run) = self.gallery.slides.active.as_mut()
            && run.binding == Binding::Resolving
        {
            run.binding = Binding::Load(id);
        }
    }

    fn open_slide(&mut self, automatic: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.slideshow_live(window) {
            return self.stop_slideshow(window, cx);
        }
        let Some(run) = self.gallery.slides.active.as_mut() else {
            return;
        };
        run.timer = None;
        if run.binding == Binding::Resolving {
            self.inputs.cancel_slide_resolution();
        }
        run.binding = Binding::Dispatch { automatic };
        let slot = run.sequence.slot();
        let Some(row) = self.gallery.rows.photo_at_slot(slot) else {
            return self.stop_slideshow(window, cx);
        };
        match (self.gallery.source, self.inputs.gallery_source()) {
            (None, None) => self.open_gallery_row(slot, window, cx),
            (Some(grant), Some(browser)) => {
                let Some(selected) = grant.selected(browser, row) else {
                    return self.stop_slideshow(window, cx);
                };
                self.open_source_row(slot, selected, window, cx);
            }
            _ => return self.stop_slideshow(window, cx),
        }
        if self.gallery.slides.active.as_ref().is_some_and(|run| {
            matches!(run.binding, Binding::Dispatch { .. })
                || (run.binding == Binding::Resolving && !self.inputs.slide_resolving())
        }) {
            self.stop_slideshow(window, cx);
        }
    }

    pub(in crate::ui) fn step_slideshow(
        &mut self,
        step: QueueStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(run) = self.gallery.slides.active.as_mut() else {
            return false;
        };
        run.sequence.step(step == QueueStep::Next);
        self.open_slide(false, window, cx);
        true
    }

    pub(super) fn pick_slide(
        &mut self,
        row: Row,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(run) = self.gallery.slides.active.as_mut() {
            if row.photo && run.sequence.choose(row.slot) {
                // An explicit re-selection of the current slide restarts its
                // hold without issuing a duplicate open for a playing row.
                if let Binding::Load(id) = run.binding
                    && self.gallery.rows.target() == Some(row.slot)
                    && self.player.is_current(id)
                    && self.player.phase() != Phase::Failed
                {
                    self.slideshow_frame(id, window, cx);
                } else {
                    self.open_slide(false, window, cx);
                }
                return true;
            }
            self.stop_slideshow(window, cx);
        }
        false
    }

    pub(in crate::ui) fn slideshow_frame(
        &mut self,
        id: LoadId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.gallery.slideshow_loaded(id) || self.player.phase() == Phase::Opening {
            return;
        }
        let ready = self.player.phase() != Phase::Failed;
        if ready && !self.player.state().still_image {
            self.stop_slideshow(window, cx);
            return;
        }
        if ready && !self.photo_current(id) {
            return;
        }
        let interval = self.gallery.slides.interval();
        let Some(run) = self.gallery.slides.active.as_mut() else {
            return;
        };
        if !ready {
            run.binding = Binding::Failed(id);
        }
        match run.sequence.settle(ready, Instant::now(), interval) {
            Outcome::Ignored => {}
            Outcome::Timed => self.schedule_slide(window, cx),
            Outcome::Exhausted => {
                self.stop_slideshow(window, cx);
                self.message = Some(self.appearance.label(
                    "选区内的照片均无法打开，轮播已结束",
                    "Slideshow ended because no selected photo could open",
                ));
            }
        }
    }

    fn schedule_slide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.gallery.slides.active.as_mut() else {
            return;
        };
        run.timer = None;
        let (Some(id), Some(alarm)) = (run.binding.load(), run.sequence.alarm()) else {
            return;
        };
        let wait = cx
            .background_executor()
            .timer(alarm.saturating_duration_since(Instant::now()));
        run.timer = Some(cx.spawn_in(window, async move |view, cx| {
            wait.await;
            let _ = view.update_in(cx, |view, window, cx| {
                let Some(run) = view
                    .gallery
                    .slides
                    .active
                    .as_ref()
                    .filter(|run| run.sequence.owns(&alarm))
                else {
                    return;
                };
                if !view.slideshow_live(window)
                    || !view.gallery.slideshow_loaded(id)
                    || !run.binding.current(&view.player)
                    || view.inputs.gallery_target(&view.player) != view.gallery.rows.target()
                {
                    view.stop_slideshow(window, cx);
                } else if Instant::now() < *alarm {
                    view.schedule_slide(window, cx);
                } else if let Some(run) = view.gallery.slides.active.as_mut() {
                    run.sequence.step(true);
                    view.open_slide(true, window, cx);
                }
            });
        }));
        cx.notify();
    }
}

#[test]
fn failed_load_owns_its_error_hold_but_cannot_advance_a_reopened_copy() {
    let mut player = iris_app::Player::default();
    let id = player.open("same.png".into()).unwrap().id();
    let pending = Binding::Load(id);
    assert!(pending.current(&player));
    assert!(player.failed(id));
    assert!(!pending.current(&player));
    let failed = Binding::Failed(id);
    assert!(failed.current(&player));
    assert_eq!(failed.load(), Some(id));
    let next = player.open("same.png".into()).unwrap().id();
    assert!(!failed.current(&player));
    assert_ne!(failed.load(), Some(next));
    assert!(player.failed(next));
    assert_ne!(failed.load(), Binding::Failed(next).load());
    assert!(player.close());
    assert!(!Binding::Failed(next).current(&player));
    assert!(!Binding::Resolving.current(&player));
    assert!(Binding::Dispatch { automatic: true }.load().is_none());
}

#[test]
fn slideshow_bindings_follow_the_keymap_and_leave_button_activation_local() {
    use iris_app::shortcuts::{Chord, Command, Content, Edit, Focus, Host, Keymap, Route, Scheme};

    for host in [Host::Mac, Host::Other] {
        let mut map = Keymap::new(host, Scheme::Iris);
        let resolve = |map: &Keymap, focus, key| {
            map.resolve(Content::Image, focus, &Chord::parse(key).unwrap())
        };
        for (key, action) in [
            ("p", Command::ToggleSlideshow),
            ("shift-p", Command::PhotoShuffle),
            ("space", Command::PhotoAdvance),
        ] {
            assert_eq!(resolve(&map, Focus::Content, key), Route::Command(action));
            assert_eq!(resolve(&map, Focus::Modal, key), Route::Local);
        }
        assert_eq!(resolve(&map, Focus::Button, "space"), Route::Local);
        let disabled = map
            .edit(Command::ToggleSlideshow, Content::Image, Edit::Disable)
            .unwrap();
        map.confirm(disabled).unwrap();
        assert_ne!(
            resolve(&map, Focus::Content, "p"),
            Route::Command(Command::ToggleSlideshow)
        );
        assert_eq!(
            resolve(&map, Focus::Content, "shift-p"),
            Route::Command(Command::PhotoShuffle)
        );
    }
}
