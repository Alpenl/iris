//! The photo slideshow timer and its feedback.

use std::time::Instant;

use gpui::Context;
use iris_app::{SlideshowContext, SlideshowInterval, SlideshowTick, UiLocale};
use iris_core::catalog::MediaFilter;
use iris_core::library::Kind;

use crate::ui::WindowShell;

impl WindowShell {
    fn slideshow_context(&self) -> SlideshowContext {
        let image = &self.active().image;
        let zoomed_or_panned = image.zoomed()
            || image.pan[0].abs() > 1e-4
            || image.pan[1].abs() > 1e-4
            || self.active().drag_origin.is_some();
        SlideshowContext {
            media_kind: if self.photo_open_failed() {
                Some(Kind::Photo)
            } else {
                self.playback_view().kind()
            },
            zoomed_or_panned: zoomed_or_panned && !self.photo_open_failed(),
            overlay_open: self.has_blocking_overlay() || self.overlays.info_open,
            load_pending: self.media_load_pending() || self.playback_view().photo_decode_pending(),
        }
    }

    pub(in crate::ui) fn toggle_slideshow_shuffle(&mut self, cx: &mut Context<Self>) {
        if self.playback().photo_selection_uri().is_none() || self.gallery_open() {
            return;
        }
        self.catalog_ui.slideshow.toggle_shuffle();
        let wb = self
            .app
            .workbench_mut()
            .set_slideshow_shuffle(self.catalog_ui.slideshow.shuffled());
        self.apply_workbench_changes(wb, None, cx);
        let loc = self.ui_locale();
        self.show_toast(
            if self.catalog_ui.slideshow.shuffled() {
                loc.pick("随机顺序", "Shuffle On")
            } else {
                loc.pick("按顺序", "In Order")
            },
            cx,
        );
        self.notify_ui(cx);
    }

    pub(in crate::ui) fn stop_slideshow(&mut self) {
        self.catalog_ui.slideshow.stop();
        self.catalog_ui.slideshow_task = None;
    }

    pub(in crate::ui) fn toggle_slideshow(&mut self, show_osd: bool, cx: &mut Context<Self>) {
        let loc = self.ui_locale();
        let active = self.catalog_ui.slideshow.toggle();
        if active && self.active().image.zoomed() {
            self.fit_image(cx);
        }
        let interval = self.catalog_ui.slideshow.interval().label(loc);
        self.reschedule_slideshow_timer(cx);
        let msg = if active {
            match loc {
                UiLocale::ZhHans => format!("幻灯片，每张 {interval}"),
                UiLocale::En => format!("Slideshow, {interval} each"),
            }
        } else {
            loc.pick("幻灯片已暂停", "Slideshow paused").into()
        };
        if show_osd {
            self.show_osd(msg, cx);
        }
        self.notify_ui(cx);
    }

    pub(super) fn set_slideshow_interval(
        &mut self,
        interval: SlideshowInterval,
        cx: &mut Context<Self>,
    ) {
        if !self.catalog_ui.slideshow.set_interval(interval) {
            return;
        }
        let wb = self.app.workbench_mut().set_slideshow_interval(interval);
        self.apply_workbench_changes(wb, None, cx);
        if self.catalog_ui.slideshow.is_active() {
            self.reschedule_slideshow_timer(cx);
        }
        self.notify_ui(cx);
    }

    fn handle_slideshow_tick(
        &mut self,
        generation: u64,
        from_queue: bool,
        album_anchor: Option<&iris_core::media_uri::MediaUri>,
        interval: std::time::Duration,
        cx: &mut Context<Self>,
    ) -> Option<std::time::Duration> {
        let ctx = self.slideshow_context();
        match self
            .catalog_ui
            .slideshow
            .on_tick(generation, ctx, Instant::now())
        {
            SlideshowTick::Advance => {
                // Clearing the queue or opening another folder/archive must not silently
                // turn the running slideshow into one of the newly visible photos.
                let in_queue = self.app.photo_queue_active();
                let same_album = album_anchor.is_none_or(|anchor| {
                    self.playback()
                        .photo_selection_uri()
                        .as_ref()
                        .is_some_and(|cur| anchor.same_photo_album(cur))
                });
                if in_queue == from_queue
                    && same_album
                    && let Some(target) = self.app.slideshow_target(&mut self.catalog_ui.slideshow)
                {
                    self.photos.direction = 1;
                    self.apply_step_action(target, true, cx);
                    Some(interval)
                } else {
                    self.catalog_ui.slideshow.stop();
                    self.notify_ui(cx);
                    None
                }
            }
            SlideshowTick::Hold(remaining) => Some(remaining),
            SlideshowTick::StopNonPhoto => {
                self.notify_ui(cx);
                None
            }
            SlideshowTick::Inactive => None,
        }
    }

    fn reschedule_slideshow_timer(&mut self, cx: &mut Context<Self>) {
        self.catalog_ui.slideshow_task = None;
        if !self.catalog_ui.slideshow.is_active() {
            return;
        }
        let generation = self.catalog_ui.slideshow.generation();
        let from_queue = self.app.photo_queue_active();
        let album_anchor = if from_queue || self.catalog().filter() == MediaFilter::FavoritesOnly {
            None
        } else {
            self.playback().photo_selection_uri()
        };
        let interval = self.catalog_ui.slideshow.interval().duration();
        self.catalog_ui.slideshow_task = Some(cx.spawn(async move |this, cx| {
            let mut delay = interval;
            loop {
                cx.background_executor().timer(delay).await;
                let Ok(Some(next)) = this.update(cx, |this, cx| {
                    this.handle_slideshow_tick(
                        generation,
                        from_queue,
                        album_anchor.as_ref(),
                        interval,
                        cx,
                    )
                }) else {
                    break;
                };
                delay = next;
            }
            let _ = this.update(cx, |this, _| {
                if !this.catalog_ui.slideshow.is_active() {
                    this.catalog_ui.slideshow_task = None;
                }
            });
        }));
    }
}
