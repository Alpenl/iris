//! Source-owned gestures. Only the final command crosses the Wasm boundary.
use super::*;
use gpui::{RenderImage, ScrollDelta, StyledImage, TouchPhase};
use iris_api::v2::ViewportGesture as Gesture;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

const SNAP: f64 = 0.18;
const FADE: f64 = 0.12;

struct Release {
    at: Instant,
    from: f64,
    commit: bool,
    ready: Option<Instant>,
}

pub(super) struct Swipe {
    generation: u64,
    owner: String,
    delta: [f64; 2],
    axis: Option<usize>,
    last: Instant,
    starting: bool,
    offset: f64,
    release: Option<Release>,
    cover: Option<Arc<RenderImage>>,
    title: String,
}

impl Swipe {
    fn new(generation: u64, owner: String) -> Self {
        Self {
            generation,
            owner,
            delta: [0.; 2],
            axis: None,
            last: Instant::now(),
            starting: true,
            offset: 0.,
            release: None,
            cover: None,
            title: String::new(),
        }
    }

    // AppKit maps both MayBegin and Began to Started. Keep the first delta
    // without inheriting movement from a different source or an interrupted swipe.
    fn continues(&self, generation: u64, owner: &str, phase: TouchPhase) -> bool {
        self.generation == generation
            && self.owner == owner
            && (phase != TouchPhase::Started || self.starting)
    }

    fn sample(&mut self, phase: TouchPhase, delta: [f64; 2]) -> Option<Gesture> {
        if self.release.is_some() || !delta.into_iter().all(f64::is_finite) {
            return None;
        }
        self.last = Instant::now();
        self.starting = phase == TouchPhase::Started;
        self.delta[0] += delta[0];
        self.delta[1] += delta[1];
        let [x, y] = self.delta.map(f64::abs);
        if self.axis.is_none() && x.max(y) >= 6. && x.max(y) > 1.2 * x.min(y) {
            self.axis = Some(usize::from(y > x));
        }
        let axis = self.axis?;
        Some(match (axis, self.delta[axis] < 0.) {
            (1, true) => Gesture::SwipeUp,
            (1, false) => Gesture::SwipeDown,
            (_, true) => Gesture::SwipeLeft,
            (_, false) => Gesture::SwipeRight,
        })
    }
    fn threshold(&self, extent: f64) -> bool {
        self.axis
            .is_some_and(|i| self.delta[i].abs() >= (extent * 0.12).clamp(44., 96.))
    }
}

impl WindowShell {
    fn gesture_bindings(&self) -> Option<(&str, &BTreeMap<Gesture, String>)> {
        let ctx = self.input_context();
        if !self.settings().plugin_gestures
            || ctx.media != Some(Kind::Video)
            || ctx.overlay
            || ctx.zoomed
            || self.active().is_hidden_for_workbench()
            || !self.playback_view().is_loaded()
            || self.media_load_pending()
        {
            return None;
        }
        self.plugins().viewport_gestures()
    }

    fn swipe_bindings(&self) -> Option<(&str, &BTreeMap<Gesture, String>)> {
        self.gesture_bindings()
            .filter(|(_, b)| b.keys().any(|g| *g != Gesture::DoubleClick))
    }

    pub(super) fn gesture_command(&self, gesture: Gesture) -> Option<(String, String)> {
        let (owner, bindings) = self.gesture_bindings()?;
        Some((owner.to_owned(), bindings.get(&gesture)?.clone()))
    }

    fn pan_swipe(&mut self, axis: usize, offset: f64) {
        let image = self.active().image;
        let mut pan = image.pan;
        if offset != 0.
            && let Some((w, h)) = self.active_video_display_size()
        {
            let (viewport, _) = self.image_geometry();
            let size = [f64::from(w), f64::from(h)];
            let fit = (viewport[0] / size[0]).min(viewport[1] / size[1]);
            pan[axis] += offset / (size[axis] * fit).max(1.);
        }
        let _ = self.app.playback_mut().transform_view(image.zoom, pan);
    }

    fn finish_swipe(&mut self, generation: u64, cx: &mut Context<Self>) {
        if generation == self.playback().load_generation() {
            self.pan_swipe(0, 0.);
        }
        self.notify_ui(cx);
    }

    pub(super) fn handle_swipe(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let ScrollDelta::Pixels(delta) = ev.delta else {
            return false;
        };
        let modified = ev.modifiers.modified();
        if self
            .active()
            .swipe
            .as_ref()
            .is_some_and(|s| s.release.is_some())
        {
            return !modified;
        }
        let previous = self.active_mut().swipe.take();
        let generation = self.playback().load_generation();
        let Some((owner, bindings)) = self
            .swipe_bindings()
            .filter(|_| !modified && window.is_window_active())
        else {
            if let Some(s) = previous {
                self.finish_swipe(s.generation, cx);
                return !modified;
            }
            return false;
        };
        let (phase, sign) = platform::trackpad_phase(ev.touch_phase);
        let mut s = match previous {
            Some(s) if s.continues(generation, owner, phase) => s,
            _ if phase == TouchPhase::Started => Swipe::new(generation, owner.to_owned()),
            Some(s) => {
                self.finish_swipe(s.generation, cx);
                return true;
            }
            // A macOS momentum tail must not change the next episode's volume.
            None => return platform::UNPHASED_SCROLL_TAIL,
        };
        let gesture = s.sample(
            phase,
            [
                f64::from(f32::from(delta.x)) * sign,
                f64::from(f32::from(delta.y)) * sign,
            ],
        );
        let axis = s.axis.unwrap_or(1);
        let extent = self.image_geometry().0[axis].max(1.);
        let command = gesture.and_then(|g| bindings.get(&g));
        if let Some(id) = command {
            s.offset = s.delta[axis].clamp(-extent, extent);
            let neighbor = (axis == 1)
                .then(|| self.plugins().gesture_neighbor(s.offset < 0.))
                .flatten();
            s.cover = neighbor.and_then(|i| self.plugin_playback_cover(Some(i)));
            let title = neighbor
                .and_then(|i| self.plugins().playlist().get(i))
                .map(|row| &row.title)
                .or_else(|| {
                    self.plugins()
                        .window()
                        .commands()
                        .into_iter()
                        .find(|(pid, _, c)| *pid == s.owner && c.id == *id)
                        .map(|(_, _, c)| &c.title)
                });
            if let Some(title) = title {
                s.title.clone_from(title);
            } else {
                s.title.clear();
            }
        } else {
            s.offset = 0.;
        }
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            let commit = phase == TouchPhase::Ended && s.threshold(extent) && command.is_some();
            s.release = Some(Release {
                at: Instant::now(),
                from: s.offset,
                commit,
                ready: None,
            });
            if commit && let Some(id) = command.cloned() {
                self.invoke_plugin_command(&s.owner, &id, window, cx);
            }
        }
        if generation == self.playback().load_generation() {
            self.pan_swipe(axis, s.offset);
        }
        self.active_mut().swipe = Some(s);
        self.swipe_frame(window, cx);
        self.notify_ui(cx);
        true
    }

    fn swipe_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Cancellation and a fresh gesture can share a queued frame. GPUI 0.3
        // request_animation_frame requires an active render view, absent in scroll callbacks.
        if std::mem::replace(&mut self.active_mut().swipe_frame_pending, true) {
            return;
        }
        let weak = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = weak.update(cx, |shell, cx| {
                shell.active_mut().swipe_frame_pending = false;
                let Some(mut s) = shell.active_mut().swipe.take() else {
                    return;
                };
                let axis = s.axis.unwrap_or(1);
                let changed = s.generation != shell.playback().load_generation();
                let owner = shell
                    .plugins()
                    .active_stream_meta()
                    .and_then(|m| m.plugin_id.as_deref());
                let mut done = !shell.settings().plugin_gestures
                    || shell.active().is_hidden_for_workbench()
                    || owner.is_some_and(|id| id != s.owner)
                    || !window.is_window_active();
                if let Some(release) = &mut s.release {
                    let elapsed = release.at.elapsed().as_secs_f64();
                    let target = if release.commit {
                        release.from.signum() * shell.image_geometry().0[axis]
                    } else {
                        0.
                    };
                    s.offset =
                        target + (release.from - target) * (1. - elapsed / SNAP).max(0.).powi(3);
                    let view = shell.playback_view();
                    if changed
                        && view.is_loaded()
                        && !view.state().buffering
                        && shell.active_video_display_size().is_some()
                        && elapsed >= SNAP
                    {
                        release.ready.get_or_insert_with(Instant::now);
                    }
                    done |= release
                        .ready
                        .is_some_and(|t| t.elapsed().as_secs_f64() >= FADE)
                        || (!release.commit && elapsed >= SNAP)
                        || elapsed > 5.
                        || (!changed && elapsed > 0.65 && !shell.media_load_pending())
                        || view.is_failed();
                    if !done && !changed && elapsed < SNAP {
                        shell.pan_swipe(axis, s.offset);
                    }
                } else {
                    done |= changed
                        || shell.swipe_bindings().is_none_or(|(pid, _)| pid != s.owner)
                        || s.last.elapsed() > Duration::from_millis(800);
                }
                if done {
                    shell.finish_swipe(s.generation, cx);
                } else {
                    if s.release.is_some() {
                        shell.notify_ui(cx);
                    }
                    shell.active_mut().swipe = Some(s);
                    shell.swipe_frame(window, cx);
                }
            });
        });
    }

    pub(super) fn swipe_preview(&self, t: ThemeTokens) -> Option<Div> {
        if let Some((_, bindings)) = self.swipe_bindings() {
            for (gesture, next) in [(Gesture::SwipeUp, true), (Gesture::SwipeDown, false)] {
                if bindings.contains_key(&gesture)
                    && let Some(i) = self.plugins().gesture_neighbor(next)
                {
                    self.plugin_playback_cover(Some(i));
                }
            }
        }
        let s = self.active().swipe.as_ref()?;
        if s.offset == 0. {
            return None;
        }
        let axis = s.axis?;
        let mut pos = [0.; 2];
        pos[axis] = s.offset - s.offset.signum() * self.image_geometry().0[axis];
        let fade = s
            .release
            .as_ref()
            .and_then(|r| r.ready)
            .map_or(0., |t| t.elapsed().as_secs_f64() / FADE);
        Some(
            div()
                .absolute()
                .size_full()
                .left(px(pos[0] as f32))
                .top(px(pos[1] as f32))
                .bg(t.window_bg)
                .opacity((1. - fade).max(0.) as f32)
                .flex()
                .items_center()
                .justify_center()
                .when_some(s.cover.clone(), |d, img| {
                    d.child(
                        gpui::img(img)
                            .absolute()
                            .inset_0()
                            .size_full()
                            .object_fit(gpui::ObjectFit::Contain),
                    )
                })
                .child(
                    div()
                        .relative()
                        .bg(t.overlay)
                        .rounded(t.radius_md)
                        .px(px(14.))
                        .py(px(8.))
                        .text_color(t.text)
                        .child(s.title.clone()),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_start_keeps_the_first_sample_only_for_the_same_contact() {
        let mut s = Swipe::new(1, "a".into());
        s.sample(TouchPhase::Started, [0., -25.]);
        assert!(s.continues(1, "a", TouchPhase::Started));
        assert!(!s.continues(2, "a", TouchPhase::Started));
        assert!(!s.continues(1, "b", TouchPhase::Started));
        s.sample(TouchPhase::Started, [0., -20.]);
        s.sample(TouchPhase::Moved, [0., -30.]);
        assert!(s.threshold(600.));
        assert!(!s.continues(1, "a", TouchPhase::Started));
    }

    #[test]
    fn swipe_axis_threshold_reversal_and_inertia() {
        let mut s = Swipe::new(1, "test".into());
        assert_eq!(s.sample(TouchPhase::Moved, [5., -5.]), None);
        assert_eq!(
            s.sample(TouchPhase::Moved, [1., -20.]),
            Some(Gesture::SwipeUp)
        );
        assert!(!s.threshold(600.));
        assert_eq!(
            s.sample(TouchPhase::Moved, [150., -80.]),
            Some(Gesture::SwipeUp)
        );
        assert!(s.threshold(600.));
        assert_eq!(
            s.sample(TouchPhase::Moved, [0., 200.]),
            Some(Gesture::SwipeDown)
        );
        s.release = Some(Release {
            at: Instant::now(),
            from: 95.,
            commit: true,
            ready: None,
        });
        assert_eq!(s.sample(TouchPhase::Moved, [0., 200.]), None);
        let mut h = Swipe::new(1, "test".into());
        assert_eq!(
            h.sample(TouchPhase::Moved, [-60., 1.]),
            Some(Gesture::SwipeLeft)
        );
        assert_eq!(
            h.sample(TouchPhase::Moved, [150., 1.]),
            Some(Gesture::SwipeRight)
        );
    }
}
