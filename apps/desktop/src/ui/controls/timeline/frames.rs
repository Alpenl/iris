//! One debounced request per pointer, with a lifetime independent of playback.
use super::{Desktop, scrub::Preview};
use crate::startup::Mode;
use futures::channel::oneshot;
use gpui::{Context, RenderImage, Task, Window};
use iris_base::rt::CancelToken;
use iris_media::{Error, Thumbnail};
use std::{sync::Arc, time::Duration};

pub(super) struct Picture {
    pub at: Duration,
    pub image: Arc<RenderImage>,
    _retire: oneshot::Sender<()>,
}

pub(super) struct Request {
    token: CancelToken,
    pub picture: Option<Picture>,
    pub finished: bool,
    _work: Task<()>,
}

impl Drop for Request {
    fn drop(&mut self) {
        self.token.cancel();
    }
}

impl Desktop {
    fn show_preview(
        &mut self,
        result: Option<Thumbnail>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(request) = &mut self.timeline.frame else {
            return;
        };
        request.finished = true;
        cx.notify();
        let Some(frame) = result.filter(|frame| self.player.is_current(frame.load)) else {
            return;
        };
        // GPUI expects BGRA byte order in its image container.
        let Some(pixels) = image::RgbaImage::from_raw(frame.width, frame.height, frame.bgra) else {
            return;
        };
        let image = Arc::new(RenderImage::new([image::Frame::new(pixels)]));
        // A seek or load change can invalidate a result without a Window
        // parameter. Retire its atlas entry in the exact window that uploaded it.
        let (retire, retired) = oneshot::channel();
        request.picture = Some(Picture {
            at: frame.at,
            image: image.clone(),
            _retire: retire,
        });
        cx.spawn_in(window, async move |weak, cx| {
            let _ = retired.await;
            let _ = weak.update_in(cx, |_, window, _| {
                let _ = window.drop_image(image);
            });
        })
        .detach();
    }

    fn current_pointer(&self, preview: Preview, window: &Window) -> bool {
        self.mode == Mode::Normal
            && self.player.state().can_step_frames
            && window.is_window_active()
            && window.is_visible()
            && self.timeline_range() == Some(preview.range)
            && self.timeline.scrub.preview == Some(preview)
    }

    fn preview_live(&self, preview: Preview, token: &CancelToken, window: &Window) -> bool {
        self.current_pointer(preview, window)
            && !token.is_cancelled()
            && self
                .timeline
                .frame
                .as_ref()
                .is_some_and(|r| r.token.same_token(token))
    }

    pub(super) fn request_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.timeline.frame = None;
        let Some(preview) = self.timeline.scrub.preview else {
            return;
        };
        if !self.timeline.tip.picture || !self.current_pointer(preview, window) {
            return;
        }
        let token = CancelToken::new();
        let worker = token.clone();
        let work = cx.spawn_in(window, async move |weak, cx| {
            let mut result = None;
            for round in 0..=5 {
                let wait = if round == 0 { 160 } else { 45 };
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let (send, receive) = oneshot::channel();
                let submitted = weak.update_in(cx, |view, window, _| {
                    if !view.preview_live(preview, &worker, window) {
                        return Err(Error::Closed);
                    }
                    view.media.as_mut().ok_or(Error::Closed)?.preview(
                        preview.at(),
                        worker.clone(),
                        move |frame| {
                            let _ = send.send(frame);
                        },
                    )
                });
                match submitted {
                    Ok(Err(Error::Busy)) => continue,
                    Ok(Ok(())) => result = receive.await.ok().flatten(),
                    _ => {}
                }
                break;
            }
            let _ = weak.update_in(cx, |view, window, cx| {
                if view.preview_live(preview, &worker, window) {
                    view.show_preview(result, window, cx);
                }
            });
        });
        self.timeline.frame = Some(Request {
            token,
            picture: None,
            finished: false,
            _work: work,
        });
    }
}
