//! Keep one decoded frame ahead. An owned GPUI task is either decoding that
//! frame off-thread or waiting for its deadline. Pausing never advances the
//! canvas a second time, and dropping the task cancels a pending timer.
mod decode;

use std::fs::File;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use iris_core::photo::{FileVersion, Photo};
use iris_core::player::Prepared;

use super::{DecodeScope, Frame, PhotoRequest, WindowShell, platform};
use crate::platform::{PhotoCharge, PhotoPixels};

struct Stream {
    frames: decode::Frames,
    orientation: u16,
    _memory: PhotoCharge<'static>,
    #[cfg(windows)]
    source_id: Arc<()>,
}

struct Next {
    pixels: Arc<PhotoPixels>,
    hold: Duration,
    stream: Stream,
}

impl Stream {
    fn open(prepared: &Prepared, photo: &Photo, scope: &DecodeScope) -> Option<Next> {
        let size = photo.size?;
        let path = prepared.target()?;
        let version = photo.version()?;
        if !scope.live()
            || &FileVersion::read(path)? != version
            || photo
                .colour
                .is_some_and(|c| c.primaries != "bt.709" || c.gamma != Some("srgb"))
        {
            return None;
        }
        // Keep an immutable bounded snapshot. Seeking back to a pathname at
        // loop boundaries could splice another file into this animation.
        let mut file = File::open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !version.matches_file(&file) {
            return None;
        }
        let memory = PhotoCharge::workspace(decode::workspace(size, meta.len())?)?;
        let mut bytes = vec![0; meta.len() as usize];
        for chunk in bytes.chunks_mut(256 << 10) {
            if !scope.live() {
                return None;
            }
            file.read_exact(chunk).ok()?;
        }
        let stream = Self {
            frames: decode::Frames::new(bytes.into(), size)?,
            orientation: photo.exif_orientation.unwrap_or(1),
            _memory: memory,
            #[cfg(windows)]
            source_id: Arc::new(()),
        };
        if stream.frames.has_profile() && photo.colour.is_none() {
            // Unknown ICC data must not be silently retagged as sRGB.
            return None;
        }
        let first = stream.advance(scope)?;
        (scope.live() && version.matches_file(&file) && FileVersion::read(path)? == *version)
            .then_some(first)
    }

    fn advance(mut self, scope: &DecodeScope) -> Option<Next> {
        if !scope.live() {
            return None;
        }
        let (rgba, hold) = self.frames.advance()?;
        if !scope.live() {
            return None;
        }
        let image = platform::apply_exif_orientation(
            image::DynamicImage::ImageRgba8(rgba),
            self.orientation,
        );
        let pixels = platform::photo_from_rgba(image.into_rgba8())?;
        #[cfg(windows)]
        let pixels = {
            let mut pixels = pixels;
            Arc::get_mut(&mut pixels)?
                .source_id
                .clone_from(&self.source_id);
            pixels
        };
        Some(Next {
            pixels,
            hold,
            stream: self,
        })
    }
}

pub(in crate::ui) struct Decoded {
    pub(in crate::ui) frame: Frame,
    hit: bool,
    stream: Option<(Stream, Duration)>,
}

impl PhotoRequest {
    pub(in crate::ui) async fn decode_open(
        self,
        prepared: &Prepared,
        native_stills: bool,
    ) -> Option<Decoded> {
        let preview = prepared
            .target()
            .is_some_and(iris_core::photo::is_preview_format);
        if !preview && let Some(photo) = prepared.animation_candidate() {
            let _guard = self.scope.lock.lock().await;
            if let Some(next) = Stream::open(prepared, photo, &self.scope) {
                return Some(Decoded {
                    frame: Frame {
                        path: prepared.target()?.to_owned(),
                        version: photo.version()?.clone(),
                        pixels: next.pixels,
                        animated: true,
                    },
                    hit: false,
                    stream: Some((next.stream, next.hold)),
                });
            }
        }
        if !native_stills && !preview {
            return None;
        }
        let (frame, hit) = self.resolve(prepared).await?;
        Some(Decoded {
            frame,
            hit,
            stream: None,
        })
    }
}

struct Clock {
    deadline: Instant,
    remaining: Option<Duration>,
}

impl Clock {
    fn toggle(&mut self, now: Instant) {
        if let Some(remaining) = self.remaining.take() {
            self.deadline = now + remaining;
        } else {
            self.remaining = Some(self.deadline.saturating_duration_since(now));
        }
    }

    fn present(&mut self, now: Instant, hold: Duration) {
        // Compensate timer jitter, but never race through a backlog of frames
        // after a slow decode, sleep or a stalled window.
        let late = now.saturating_duration_since(self.deadline).min(hold / 4);
        self.deadline = now + (hold - late);
    }
}

pub(super) struct Animation {
    scope: DecodeScope,
    clock: Clock,
    ready: Option<Next>,
    task: Option<Task<()>>,
    #[cfg(any(debug_assertions, feature = "devtools"))]
    pub(super) shown: u64,
}

impl Animation {
    fn new(pending: &DecodeScope, hold: Duration) -> Self {
        // A failed replacement still advances the load generation. Serialize
        // with new decodes, but tie frame callbacks to this installed stream.
        Self {
            scope: DecodeScope {
                lock: pending.lock.clone(),
                cancelled: Default::default(),
            },
            clock: Clock {
                deadline: Instant::now() + hold,
                remaining: None,
            },
            ready: None,
            task: None,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            shown: 1,
        }
    }
}

impl Drop for Animation {
    fn drop(&mut self) {
        self.scope.cancel();
    }
}

impl WindowShell {
    pub(in crate::ui) fn photo_animated(&self) -> bool {
        self.photos.animation.is_some()
    }

    pub(in crate::ui) fn photo_animation_paused(&self) -> bool {
        self.photos
            .animation
            .as_ref()
            .is_some_and(|a| a.clock.remaining.is_some())
    }

    pub(in crate::ui) fn install_native_photo(
        &mut self,
        decoded: Decoded,
        reusable: bool,
        cx: &mut Context<Self>,
    ) {
        self.photos.install((decoded.frame, decoded.hit), reusable);
        if let Some((stream, hold)) = decoded.stream {
            self.photos.animation = Some(Animation::new(&self.photos.scope, hold));
            self.decode_next_frame(stream, cx);
        }
    }

    pub(in crate::ui) fn toggle_photo_animation(&mut self, cx: &mut Context<Self>) {
        let Some(animation) = &mut self.photos.animation else {
            return;
        };
        animation.clock.toggle(Instant::now());
        if animation.ready.is_some() {
            // Discard only a pending timer, never the in-flight decoder.
            animation.task = None;
            self.schedule_next_frame(cx);
        }
        self.notify_ui(cx);
    }

    fn decode_next_frame(&mut self, stream: Stream, cx: &mut Context<Self>) {
        let Some(animation) = &mut self.photos.animation else {
            return;
        };
        let scope = animation.scope.clone();
        animation.task = Some(cx.spawn(async move |this, cx| {
            let worker = scope.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let _guard = worker.lock.lock().await;
                    stream.advance(&worker)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !scope.live() {
                    return;
                }
                let Some(animation) = &mut this.photos.animation else {
                    return;
                };
                let Some(next) = result else {
                    // Retain the last valid frame. Reopening a damaged sequence
                    // on every tick would hide the error and spin the decoder.
                    this.photos.animation = None;
                    this.show_toast(
                        this.ui_locale().pick(
                            "动图解码中断，已保留最后一帧",
                            "Animation interrupted. Showing the last decoded frame.",
                        ),
                        cx,
                    );
                    this.notify_ui(cx);
                    return;
                };
                animation.ready = Some(next);
                animation.task = None;
                this.schedule_next_frame(cx);
            });
        }));
    }

    pub(super) fn schedule_next_frame(&mut self, cx: &mut Context<Self>) {
        let Some(animation) = &mut self.photos.animation else {
            return;
        };
        if animation.task.is_some()
            || animation.clock.remaining.is_some()
            || animation.ready.is_none()
        {
            return;
        }
        let delay = animation
            .clock
            .deadline
            .saturating_duration_since(Instant::now());
        let scope = animation.scope.clone();
        animation.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if !scope.live() {
                    return;
                }
                let covered = this.photo_open_failed();
                let Some(animation) = &mut this.photos.animation else {
                    return;
                };
                animation.task = None;
                if covered || animation.clock.remaining.is_some() {
                    return;
                }
                let Some(next) = animation.ready.take() else {
                    return;
                };
                let Some(frame) = &mut this.photos.current else {
                    return;
                };
                frame.pixels = next.pixels;
                animation.clock.present(Instant::now(), next.hold);
                #[cfg(any(debug_assertions, feature = "devtools"))]
                {
                    animation.shown += 1;
                }
                this.sync_native_photo(cx);
                this.decode_next_frame(next.stream, cx);
            });
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_history_cancels_only_uncommitted_work() {
        let mut photos = super::super::NativePhotos::default();
        let pending = photos.scope.clone();
        let mut animation = Animation::new(&pending, Duration::from_secs(1));
        animation.clock.toggle(Instant::now());
        let paused = animation.clock.remaining;
        let foreground = animation.scope.clone();
        assert!(Arc::ptr_eq(&pending.lock, &foreground.lock));
        photos.animation = Some(animation);
        photos.reusable = true;
        photos.clear_history();
        assert!(!pending.live());
        assert!(!photos.reusable);
        assert!(foreground.live());
        assert_eq!(photos.animation.as_ref().unwrap().clock.remaining, paused);

        let replacement = photos.scope.clone();
        photos.cancel();
        assert!(!replacement.live());
        assert!(foreground.live());
        photos.clear_viewer();
        assert!(!foreground.live());
        assert!(photos.animation.is_none());
    }

    #[test]
    fn pause_preserves_the_remaining_frame_without_a_resume_burst() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut clock = Clock {
            deadline: start + ms(120),
            remaining: None,
        };
        clock.toggle(start + ms(70));
        assert_eq!(clock.remaining, Some(ms(50)));
        clock.toggle(start + ms(1070));
        assert_eq!(clock.deadline, start + ms(1120));
        clock.present(start + ms(1122), ms(180));
        assert_eq!(clock.deadline, start + ms(1300));
        clock.present(start + ms(6000), ms(240));
        assert_eq!(clock.deadline, start + ms(6180));
    }
}
