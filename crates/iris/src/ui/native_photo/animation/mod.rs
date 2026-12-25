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
use crate::platform::{PhotoAllocError, PhotoCharge, PhotoPixels};

const BUDGET_RETRY_LIMIT: u32 = 20;
const BUDGET_RETRY_DELAY: Duration = Duration::from_millis(150);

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
    fn open_bytes(bytes: Arc<[u8]>, photo: &Photo, scope: &DecodeScope) -> Option<Next> {
        let size = photo.size?;
        if !scope.live()
            || photo
                .colour
                .is_some_and(|c| c.primaries != "bt.709" || c.gamma != Some("srgb"))
        {
            return None;
        }
        let memory = PhotoCharge::workspace(decode::workspace(size, bytes.len() as u64)?)?;
        let stream = Self {
            frames: decode::Frames::new(bytes, size)?,
            orientation: photo.exif_orientation.unwrap_or(1),
            _memory: memory,
            #[cfg(windows)]
            source_id: Arc::new(()),
        };
        if stream.frames.has_profile() && photo.colour.is_none() {
            return None;
        }
        let (rgba, hold, stream) = stream.decode_next(scope)?;
        let PublishOutcome::Ready(first) = stream.publish_rgba(rgba, hold) else {
            return None;
        };
        scope.live().then_some(first)
    }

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
        let (rgba, hold, stream) = stream.decode_next(scope)?;
        let PublishOutcome::Ready(first) = stream.publish_rgba(rgba, hold) else {
            return None;
        };
        (scope.live() && version.matches_file(&file) && FileVersion::read(path)? == *version)
            .then_some(first)
    }

    fn decode_next(mut self, scope: &DecodeScope) -> Option<(image::RgbaImage, Duration, Self)> {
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
        Some((image.into_rgba8(), hold, self))
    }

    fn publish_rgba(self, rgba: image::RgbaImage, hold: Duration) -> PublishOutcome {
        let pixels = match platform::try_photo_from_rgba(rgba) {
            Ok(pixels) => pixels,
            Err(PhotoAllocError::BudgetExhausted(rgba)) => {
                return PublishOutcome::BudgetExhausted { stream: self, rgba };
            }
            Err(PhotoAllocError::Failed) => return PublishOutcome::Failed,
        };
        #[cfg(windows)]
        let pixels = {
            let mut pixels = pixels;
            let Some(inner) = Arc::get_mut(&mut pixels) else {
                return PublishOutcome::Failed;
            };
            inner.source_id.clone_from(&self.source_id);
            pixels
        };
        PublishOutcome::Ready(Next {
            pixels,
            hold,
            stream: self,
        })
    }
}

enum PublishOutcome {
    Ready(Next),
    BudgetExhausted {
        stream: Stream,
        rgba: image::RgbaImage,
    },
    Failed,
}

pub(in crate::ui) struct Decoded {
    pub(in crate::ui) frame: Frame,
    hit: bool,
    stream: Option<(Stream, Duration)>,
}

impl PhotoRequest {
    pub(in crate::ui) async fn decode_open(self, prepared: &Prepared) -> Option<Decoded> {
        let preview = prepared
            .target_uri()
            .as_ref()
            .is_some_and(super::uri_is_preview_format);
        if !preview && let Some(photo) = prepared.animation_candidate() {
            let _guard = self.scope.lock.lock().await;
            let next = if let Some(bytes) = prepared.archive_photo_bytes() {
                Stream::open_bytes(Arc::clone(bytes), photo, &self.scope)
            } else {
                Stream::open(prepared, photo, &self.scope)
            };
            if let Some(next) = next {
                return Some(Decoded {
                    frame: Frame {
                        uri: prepared.target_uri()?,
                        version: photo.version().cloned(),
                        pixels: next.pixels,
                        animated: true,
                    },
                    hit: false,
                    stream: Some((next.stream, next.hold)),
                });
            }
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

/// Explicit two-phase animation pipeline so toggling pause or hiding the
/// surface can cancel a presentation timer without ever dropping the off-thread
/// decoder task that owns [`Stream`].
enum Stage {
    /// Background task owns [`Stream`] and is decoding the next frame (kept alive for RAII cancellation).
    Decoding { _task: Task<()> },
    /// Next frame is decoded and awaiting presentation (`timer` is `None` when paused or covered).
    Ready { next: Next, timer: Option<Task<()>> },
    /// Transient handoff while presenting a frame before spawning the next decode.
    Presenting,
}

pub(super) struct Animation {
    scope: DecodeScope,
    clock: Clock,
    stage: Stage,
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
            stage: Stage::Presenting,
            #[cfg(any(debug_assertions, feature = "devtools"))]
            shown: 1,
        }
    }

    pub(super) fn is_paused(&self) -> bool {
        self.clock.remaining.is_some()
    }

    /// Cancels any armed presentation timer without touching an in-flight background decode.
    pub(super) fn pause_timer(&mut self) {
        if let Stage::Ready { timer, .. } = &mut self.stage {
            *timer = None;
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
        self.photos.animation().is_some()
    }

    pub(in crate::ui) fn photo_animation_paused(&self) -> bool {
        self.photos.animation().is_some_and(Animation::is_paused)
    }

    pub(in crate::ui) fn install_native_photo(
        &mut self,
        decoded: Decoded,
        reusable: bool,
        generation: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.photos
            .install_for_generation((decoded.frame, decoded.hit), reusable, generation);
        if let Some((stream, hold)) = decoded.stream {
            let animation = Animation::new(&self.photos.scope, hold);
            self.photos.set_animation(Some(animation));
            self.decode_next_frame(stream, cx);
        }
    }

    pub(in crate::ui) fn toggle_photo_animation(&mut self, cx: &mut Context<Self>) {
        let should_schedule = {
            let Some(animation) = self.photos.animation_mut() else {
                return;
            };
            animation.clock.toggle(Instant::now());
            animation.pause_timer();
            matches!(animation.stage, Stage::Ready { .. })
        };
        if should_schedule {
            self.schedule_next_frame(cx);
        }
        self.notify_ui(cx);
    }

    fn decode_next_frame(&mut self, stream: Stream, cx: &mut Context<Self>) {
        let Some(scope) = self.photos.animation().map(|a| a.scope.clone()) else {
            return;
        };
        let bg = cx.background_executor().clone();
        let task = cx.spawn(async move |this, cx| {
            let worker = scope.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let decoded = {
                        let _guard = worker.lock.lock().await;
                        stream.decode_next(&worker)
                    };
                    let (mut rgba, hold, mut stream) = decoded?;
                    let mut attempts = 0;
                    loop {
                        if !worker.live() {
                            return None;
                        }
                        match stream.publish_rgba(rgba, hold) {
                            PublishOutcome::Ready(next) => return Some(next),
                            PublishOutcome::BudgetExhausted {
                                stream: returned_stream,
                                rgba: returned,
                            } if attempts < BUDGET_RETRY_LIMIT => {
                                stream = returned_stream;
                                rgba = returned;
                                attempts += 1;
                                // Wait outside `worker.lock` so other decodes and teardown proceed.
                                bg.timer(BUDGET_RETRY_DELAY).await;
                            }
                            PublishOutcome::BudgetExhausted { .. } | PublishOutcome::Failed => {
                                return None;
                            }
                        }
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !scope.live() {
                    return;
                }
                if this.photos.animation().is_none() {
                    return;
                }
                let Some(next) = result else {
                    // Retain the last valid frame. Reopening a damaged sequence
                    // on every tick would hide the error and spin the decoder.
                    this.photos.stop_animation();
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
                if let Some(animation) = this.photos.animation_mut() {
                    animation.stage = Stage::Ready { next, timer: None };
                }
                this.schedule_next_frame(cx);
            });
        });
        if let Some(animation) = self.photos.animation_mut() {
            animation.stage = Stage::Decoding { _task: task };
        }
    }

    pub(super) fn schedule_next_frame(&mut self, cx: &mut Context<Self>) {
        if self.photo_surface_covered() {
            self.photos.pause_animation_timer();
            return;
        }
        let (delay, scope) = {
            let Some(animation) = self.photos.animation() else {
                return;
            };
            if animation.is_paused() {
                return;
            }
            let Stage::Ready { timer: None, .. } = &animation.stage else {
                return;
            };
            (
                animation
                    .clock
                    .deadline
                    .saturating_duration_since(Instant::now()),
                animation.scope.clone(),
            )
        };
        let timer_task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                if !scope.live() {
                    return;
                }
                let covered = this.photo_surface_covered();
                let next = {
                    let Some(animation) = this.photos.animation_mut() else {
                        return;
                    };
                    animation.pause_timer();
                    if covered || animation.is_paused() {
                        return;
                    }
                    match std::mem::replace(&mut animation.stage, Stage::Presenting) {
                        Stage::Ready { next, .. } => next,
                        other => {
                            animation.stage = other;
                            return;
                        }
                    }
                };
                if !this.photos.replace_active_pixels(next.pixels) {
                    return;
                }
                if let Some(animation) = this.photos.animation_mut() {
                    animation.clock.present(Instant::now(), next.hold);
                    #[cfg(any(debug_assertions, feature = "devtools"))]
                    {
                        animation.shown += 1;
                    }
                }
                this.sync_native_photo(cx);
                this.decode_next_frame(next.stream, cx);
            });
        });
        if let Some(animation) = self.photos.animation_mut()
            && let Stage::Ready { timer, .. } = &mut animation.stage
        {
            *timer = Some(timer_task);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_history_cancels_only_uncommitted_work() {
        let mut photos = super::super::NativePhotos::default();
        let pending = photos.scope.clone();
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/preview/plain.jxl");
        let frame = Frame {
            uri: iris_core::media_uri::MediaUri::Local(std::path::PathBuf::from("anim.gif")),
            version: FileVersion::read(&sample),
            pixels: platform::photo_from_rgba(image::RgbaImage::new(1, 1)).unwrap(),
            animated: true,
        };
        photos.install((frame, false), true);
        let mut animation = Animation::new(&pending, Duration::from_secs(1));
        animation.clock.toggle(Instant::now());
        let paused = animation.clock.remaining;
        let foreground = animation.scope.clone();
        assert!(Arc::ptr_eq(&pending.lock, &foreground.lock));
        photos.set_animation(Some(animation));
        photos.clear_history();
        assert!(!pending.live());
        assert!(!photos.is_reusable());
        assert!(foreground.live());
        assert_eq!(photos.animation().unwrap().clock.remaining, paused);

        let replacement = photos.scope.clone();
        photos.cancel();
        assert!(!replacement.live());
        assert!(foreground.live());
        photos.clear_viewer();
        assert!(!foreground.live());
        assert!(photos.animation().is_none());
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
