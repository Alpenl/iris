//! Source-owned gestures. Only the final command crosses the Wasm boundary.
use super::*;
use gpui::{RenderImage, ScrollDelta, StyledImage, TouchPhase};
use iris_api::v2::ViewportGesture as Gesture;
use std::{collections::BTreeMap, sync::Arc, time::Instant};

const SNAP: f64 = 0.18;
const FADE: f64 = 0.12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Slide {
    AwaitingSource,
    Advance,
    Return,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SourceChange {
    Unchanged,
    Pending,
    Replaced,
}

struct Release {
    at: Instant,
    from: f64,
    slide: Slide,
    ready: Option<Instant>,
}

impl Release {
    fn new(from: f64, dispatched: bool) -> Self {
        Self {
            at: Instant::now(),
            from,
            slide: if dispatched {
                Slide::AwaitingSource
            } else {
                Slide::Return
            },
            ready: None,
        }
    }

    // A command can open media, show a boundary notice or do something else.
    // Keep the current frame until the source actually starts a load. The
    // preview's playlist position never determines whether to turn the page.
    fn offset(&mut self, now: Instant, extent: f64, current: f64, source: SourceChange) -> f64 {
        let next = match self.slide {
            Slide::AwaitingSource if source != SourceChange::Unchanged => Slide::Advance,
            Slide::AwaitingSource if now.duration_since(self.at).as_secs_f64() < SNAP => {
                return current;
            }
            Slide::AwaitingSource => Slide::Return,
            Slide::Advance if source == SourceChange::Unchanged => Slide::Return,
            slide => slide,
        };
        if self.slide != next {
            self.slide = next;
            self.at = now;
            self.from = current;
        }
        let elapsed = now.duration_since(self.at).as_secs_f64();
        let target = if next == Slide::Advance {
            self.from.signum() * extent
        } else {
            0.
        };
        // A warm source can replace the outgoing surface before the slide
        // ends. There is no frame left to paint the trailing strip then.
        if next == Slide::Advance && source == SourceChange::Replaced {
            return target;
        }
        target + (self.from - target) * (1. - elapsed / SNAP).max(0.).powi(3)
    }
}

pub(super) struct Swipe {
    generation: u64,
    owner: String,
    delta: [f64; 2],
    axis: Option<usize>,
    starting: bool,
    offset: f64,
    release: Option<Release>,
    cover: Option<Arc<RenderImage>>,
    predecoded: bool,
    title: String,
}

impl Swipe {
    fn new(generation: u64, owner: String) -> Self {
        Self {
            generation,
            owner,
            delta: [0.; 2],
            axis: None,
            starting: true,
            offset: 0.,
            release: None,
            cover: None,
            predecoded: false,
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

    // A resumed video can accept a new gesture before mpv reports its
    // display size. Only the outgoing cover's fade needs the new surface.
    fn consumes_tail(&self, phase: TouchPhase, generation: u64, enabled: bool) -> bool {
        self.release.is_some()
            && (phase != TouchPhase::Started || self.generation == generation || !enabled)
    }

    fn sample(&mut self, phase: TouchPhase, delta: [f64; 2]) -> Option<Gesture> {
        if self.release.is_some() || !delta.into_iter().all(f64::is_finite) {
            return None;
        }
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
    fn fade_duration(&self) -> f64 {
        if self.predecoded { 0.06 } else { FADE }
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

    fn swipe_target_ready(&self, previous: u64) -> bool {
        let view = self.playback_view();
        previous != self.playback().load_generation()
            && view.is_loaded()
            && !view.state().buffering
            && self.active_video_display_size().is_some()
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
        // Only native pointer events have a matching AppKit scroll event.
        // Direct touch deltas already describe finger motion.
        let (phase, sign) = match ev.source {
            gpui::ScrollSource::Pointer => platform::trackpad_phase(ev.touch_phase),
            gpui::ScrollSource::Touch => (ev.touch_phase, 1.),
        };
        let modified = ev.modifiers.modified();
        if self.active().swipe.as_ref().is_some_and(|s| {
            s.consumes_tail(
                phase,
                self.playback().load_generation(),
                self.swipe_bindings().is_some(),
            )
        }) {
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
        let command = gesture.and_then(|g| bindings.get(&g)).cloned();
        if let Some(id) = &command {
            let distance = s.delta[axis];
            let neighbor = (axis == 1)
                .then(|| self.plugins().gesture_neighbor(distance < 0.))
                .flatten();
            let frame = gesture
                .and_then(|g| self.plugins().window().swipe_frame(g))
                .and_then(|frame| self.video_preview.swipe_image(frame));
            s.predecoded = frame.is_some();
            s.cover = frame.or_else(|| neighbor.and_then(|i| self.plugin_playback_cover(Some(i))));
            // An unlisted item may still be a valid target (e.g. a paginated
            // feed). Limit the empty preview, never the raw command distance.
            s.offset = if axis == 1 && neighbor.is_none() && !s.predecoded {
                distance / (1. + distance.abs() / (extent * 0.3))
            } else {
                distance.clamp(-extent, extent)
            };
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
            s.release = Some(Release::new(s.offset, commit));
            if commit && let Some(id) = command {
                log::debug!("swipe release predecoded={}", s.predecoded);
                if let Some(direction @ (Gesture::SwipeUp | Gesture::SwipeDown)) = gesture {
                    log::debug!("swipe commit direction={direction:?}");
                    self.plugins().window().note_video_swipe(direction);
                }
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
                let previous_offset = s.offset;
                let fade_duration = s.fade_duration();
                if let Some(release) = &mut s.release {
                    let now = Instant::now();
                    s.offset = release.offset(
                        now,
                        shell.image_geometry().0[axis],
                        previous_offset,
                        if changed {
                            SourceChange::Replaced
                        } else if shell.media_load_pending() {
                            SourceChange::Pending
                        } else {
                            SourceChange::Unchanged
                        },
                    );
                    let elapsed = now.duration_since(release.at).as_secs_f64();
                    if elapsed >= SNAP && shell.swipe_target_ready(s.generation) {
                        release.ready.get_or_insert_with(Instant::now);
                    }
                    done |= release
                        .ready
                        .is_some_and(|t| t.elapsed().as_secs_f64() >= fade_duration)
                        || (release.slide == Slide::Return && elapsed >= SNAP)
                        || elapsed > 5.
                        || shell.playback_view().is_failed();
                    if !done && !changed && elapsed < SNAP && s.offset != previous_offset {
                        shell.pan_swipe(axis, s.offset);
                    }
                } else {
                    // A stationary finger produces no samples. Only end/cancel
                    // or loss of the active gesture context finishes a held drag.
                    done |= changed || shell.swipe_bindings().is_none_or(|(id, _)| id != s.owner);
                }
                // Upgrade a held drag when the frame arrives. After release
                // keep that exact image even as the source changes generation.
                let mut frame_arrived = false;
                if !done && s.release.is_none() && !s.predecoded && axis == 1 && s.offset != 0. {
                    let gesture = if s.offset < 0. {
                        Gesture::SwipeUp
                    } else {
                        Gesture::SwipeDown
                    };
                    if let Some(frame) = shell.plugins().window().swipe_frame(gesture)
                        && let Some(image) = shell.video_preview.swipe_image(frame)
                    {
                        s.cover = Some(image);
                        s.predecoded = true;
                        frame_arrived = true;
                    }
                }
                let visual_change = frame_arrived
                    || s.offset != previous_offset
                    || (s.offset != 0. && s.release.as_ref().is_some_and(|r| r.ready.is_some()));
                if done {
                    if !changed && previous_offset != 0. {
                        shell.pan_swipe(axis, 0.);
                    }
                } else {
                    shell.active_mut().swipe = Some(s);
                    shell.swipe_frame(window, cx);
                }
                // Scroll events paint the drag. A stationary finger or a hold
                // at the end of the slide needs no paint while waiting for media.
                if visual_change || (done && previous_offset != 0.) {
                    window.refresh();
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
            .map_or(0., |t| t.elapsed().as_secs_f64() / s.fade_duration());
        Some(
            div()
                .absolute()
                .size_full()
                .left(px(pos[0] as f32))
                .top(px(pos[1] as f32))
                // GPUI applies opacity per layer. Fading an opaque background
                // together with the cover darkens the incoming video twice.
                .when(fade == 0. || s.cover.is_none(), |d| d.bg(t.window_bg))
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
                // Center the label within the revealed strip. Centering it in
                // the whole next page cuts it off during a half-height swipe.
                .when(!s.predecoded && (axis != 1 || s.offset.abs() >= 48.), |d| {
                    d.child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(axis == 1, |d| {
                                d.absolute()
                                    .h(px(s.offset.abs() as f32))
                                    .when(s.offset < 0., |d| d.top_0())
                                    .when(s.offset > 0., |d| d.bottom_0())
                            })
                            .child(
                                ellipsis_text(s.title.clone())
                                    .max_w(gpui::relative(0.8))
                                    .bg(t.overlay)
                                    .rounded(t.radius_md)
                                    .px(px(14.))
                                    .py(px(8.))
                                    .text_color(t.text),
                            ),
                    )
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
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
    fn slide_requires_a_source_load_and_rebounds_at_boundaries() {
        let mut release = Release::new(84., true);
        let at = release.at;
        let after = |ms| at + Duration::from_millis(ms);
        assert_eq!(
            release.offset(after(20), 640., 84., SourceChange::Unchanged),
            84.
        );
        assert_eq!(
            release.offset(after(180), 640., 84., SourceChange::Unchanged),
            84.
        );
        let back = release.offset(after(250), 640., 84., SourceChange::Unchanged);
        assert!((0.0..84.0).contains(&back));
        assert_eq!(
            release.offset(after(370), 640., back, SourceChange::Unchanged),
            0.
        );

        let mut release = Release::new(-120., true);
        let at = release.at;
        let after = |ms| at + Duration::from_millis(ms);
        assert_eq!(
            release.offset(at, 640., -120., SourceChange::Pending),
            -120.
        );
        assert_eq!(
            release.offset(after(200), 640., -120., SourceChange::Pending),
            -640.
        );
        // A rejected or aborted open must give the current frame back.
        assert_eq!(
            release.offset(after(220), 640., -640., SourceChange::Unchanged),
            -640.
        );
        assert_eq!(
            release.offset(after(420), 640., -640., SourceChange::Unchanged),
            0.
        );

        let mut cancelled = Release::new(-120., false);
        assert_eq!(
            cancelled.offset(
                cancelled.at + Duration::from_millis(200),
                640.,
                -120.,
                SourceChange::Pending
            ),
            0.
        );
    }

    #[test]
    fn fast_handoff_covers_the_released_surface_before_the_slide_finishes() {
        for direction in [-1., 1.] {
            let from = direction * 120.;
            let mut slide = Release::new(from, true);
            let at = slide.at;
            assert_eq!(slide.offset(at, 640., from, SourceChange::Pending), from);
            let now = at + Duration::from_millis(40);
            let moving = slide.offset(now, 640., from, SourceChange::Pending);
            assert!(moving.abs() > 120. && moving.abs() < 640.);
            assert_eq!(
                slide.offset(now, 640., moving, SourceChange::Replaced),
                direction * 640.
            );
        }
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
        s.release = Some(Release::new(95., true));
        assert_eq!(s.sample(TouchPhase::Moved, [0., 200.]), None);
        assert!(s.consumes_tail(TouchPhase::Moved, 2, true));
        assert!(s.consumes_tail(TouchPhase::Started, 1, true));
        assert!(s.consumes_tail(TouchPhase::Started, 2, false));
        assert!(!s.consumes_tail(TouchPhase::Started, 2, true));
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
