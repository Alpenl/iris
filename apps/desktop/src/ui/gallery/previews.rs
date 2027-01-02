//! The layout produces a bounded demand set. File checks and raw image
//! operations run on the background executor, never in a row renderer.
use super::*;
use crate::startup;
use gpui::{App, ObjectFit, RenderImage, WeakEntity, img};
use iris_base::fs_util::FileStamp;
use iris_media::{Error, thumbnail};
use kit::{Glyph, IconSize, ThemeTokens};
use queue::{Job, PARALLEL, Queue};
use std::{
    ops::Range,
    path::PathBuf,
    sync::{Arc, LazyLock},
};

mod cache;
mod grant;
mod queue;
mod retry;

use cache::Cache;
use grant::{Grant, Loaded, TilePixels};
use retry::Retry;

// No dedicated pool. At most three concurrent source buffers across windows.
// A waiting future yields its executor thread and checks cancellation again
// before inspecting the grant.
static SLOTS: LazyLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
    LazyLock::new(|| async_channel::bounded(PARALLEL));

struct Slot;

impl Drop for Slot {
    fn drop(&mut self) {
        let _ = SLOTS.1.try_recv();
    }
}

async fn read(job: Job, path: PathBuf, grant: Grant, known: Option<FileStamp>) -> Loaded {
    if job.stop.is_cancelled() {
        return Err(Error::Closed);
    }
    SLOTS.0.send(()).await.map_err(|_| Error::Closed)?;
    let _slot = Slot;
    if matches!(grant, Grant::Remote(_)) {
        return grant.load(&path, job.row.video, None, &job.stop);
    }
    let valid = || {
        !job.stop.is_cancelled() && startup::resolve_local(&path).as_deref() == Some(path.as_path())
    };
    if !valid() {
        return Err(Error::Open);
    }
    let result = grant.load(&path, job.row.video, known, &job.stop)?;
    if valid() {
        Ok(result)
    } else {
        Err(Error::Open)
    }
}

struct Tile {
    revision: Option<FileStamp>,
    image: Arc<RenderImage>,
}

impl Tile {
    fn upload(tile: TilePixels) -> Result<Self, Error> {
        // The worker has already converted to GPUI's BGRA byte order.
        let pixels =
            image::RgbaImage::from_raw(tile.width, tile.height, tile.bgra).ok_or(Error::Render)?;
        Ok(Self {
            revision: tile.revision,
            image: Arc::new(RenderImage::new([image::Frame::new(pixels)])),
        })
    }

    fn release(self, window: &mut Window) {
        let _ = window.drop_image(self.image);
    }
}

#[derive(Default)]
pub(super) struct Previews {
    hidden: bool,
    owner: Mount,
    range: Range<usize>,
    queue: Queue<Retry>,
    tiles: Cache<Tile>,
    /// Active background local video poster (`iris_media::poster`) tasks.
    drains: Vec<async_channel::Receiver<()>>,
}

impl Previews {
    fn prune_drains(&mut self) {
        self.drains.retain(|rx| !rx.is_closed());
    }

    fn trim(&mut self, window: &mut Window) {
        self.tiles.trim(
            self.queue.capacity(),
            |id| self.queue.visible(id),
            |tile| tile.release(window),
        );
    }

    pub(super) fn suspend(&mut self, window: &mut Window) {
        self.range = 0..0;
        self.queue.cancel();
        self.prune_drains();
        self.trim(window);
    }

    pub(super) fn recheck(&mut self, slot: usize) {
        self.queue.invalidate(slot);
    }

    pub(super) fn clear(&mut self, window: &mut Window) {
        self.range = 0..0;
        self.queue.cancel();
        self.prune_drains();
        self.tiles.trim(0, |_| false, |tile| tile.release(window));
    }

    fn receive(
        &mut self,
        job: &Job,
        result: Loaded,
        window: &mut Window,
        cx: &Context<Desktop>,
    ) -> bool {
        self.prune_drains();
        let id = job.row.id;
        let accepted = self.queue.finish(job, || {
            let refreshed = match result {
                Ok(None) if self.tiles.promote(id) => return Ok(()),
                Ok(None) => Err(Error::Open),
                Ok(Some(tile)) => Tile::upload(tile),
                Err(error) => Err(error),
            };
            let error = refreshed.as_ref().err().copied();
            if let Some(old) = self.tiles.replace(id, refreshed.ok()) {
                old.release(window);
            }
            if let Some(error) = error {
                Err(Retry::new(error, cx))
            } else {
                Ok(())
            }
        });
        if accepted {
            self.trim(window);
        }
        accepted
    }
}

impl Gallery {
    pub(in crate::ui) fn preview_visibility(
        &mut self,
        visible: bool,
        window: &mut Window,
        cx: &mut Context<Desktop>,
    ) {
        self.previews.hidden = !visible;
        if visible {
            cx.notify();
        } else {
            if self.retry_focused(window) {
                self.focus_list(window, cx);
            }
            self.previews.clear(window);
        }
    }

    pub(in crate::ui) fn cancel_previews(&mut self) {
        self.previews.hidden = true;
        self.previews.range = 0..0;
        self.previews.queue.cancel();
        self.previews.prune_drains();
        // Normal close retires the atlas via preview_visibility(false).
        // Application shutdown has no Window and destroys the atlas itself.
        // Release the remaining CPU images immediately in that path.
        self.previews.tiles = Cache::default();
    }

    /// Cancel active gallery previews and return drain receivers for any
    /// in-flight local video poster (`iris_media::poster`) tasks.
    #[allow(dead_code)]
    pub(in crate::ui) fn take_preview_drains(&mut self) -> Vec<async_channel::Receiver<()>> {
        self.previews.queue.cancel();
        self.previews
            .drains
            .drain(..)
            .filter(|rx| !rx.is_closed())
            .collect()
    }

    /// Real preview worker backlog and GPU tile texture count: `(active, pending, tiles)`.
    pub(in crate::ui) fn preview_metrics(&self) -> (usize, usize, usize) {
        (
            self.previews.queue.active_count(),
            self.previews.queue.pending_count(),
            self.previews.tiles.len(),
        )
    }
}

/// Called from a list decoration or the filmstrip's laid-out canvas. The
/// GPUI measurement pass (which probes row zero) never reaches this hook.
pub(super) fn visible(
    view: WeakEntity<Desktop>,
    owner: Mount,
    range: Range<usize>,
    window: &Window,
    cx: &mut App,
) {
    if !owner.stage(range) {
        return;
    }
    window.defer(cx, move |window, cx| {
        let range = owner.layout();
        let _ = view.update(cx, |view, cx| {
            if !view.gallery.mount.same(&owner) {
                return;
            }
            if view.gallery_stale() {
                view.gallery.previews.clear(window);
                return;
            }
            if !view.previews_enabled(window) {
                view.gallery.previews.suspend(window);
                return;
            }
            let gallery = &mut view.gallery;
            let old_retry = gallery.selected_failure().map(|retry| retry.focus.clone());
            let previews = &mut gallery.previews;
            if !previews.owner.same(&owner) {
                previews.suspend(window);
                previews.owner = owner;
            }
            if previews.range != range {
                previews.range = range.clone();
                previews
                    .queue
                    .show(range.filter_map(|index| gallery.rows.at(index).map(|row| (index, row))));
                previews.trim(window);
            }
            if let Some(previous) = old_retry
                && gallery.selected_failure().is_none()
            {
                if previous.is_focused(window) {
                    gallery.focus_list(window, cx);
                }
                cx.notify();
            }
            view.start_previews(window, cx);
        });
    });
}

impl Desktop {
    fn previews_enabled(&self, window: &Window) -> bool {
        let gallery = &self.gallery;
        window.is_visible()
            && !gallery.previews.hidden
            && !self.gallery_stale()
            && self.gallery_enabled()
            && (gallery.panel.is_some() || gallery.strip.is_some())
    }

    fn start_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.previews_enabled(window)
            || self.gallery.mount.pending()
            || !self.gallery.previews.owner.same(&self.gallery.mount)
        {
            return;
        }
        while let Some(job) = self.gallery.previews.queue.claim() {
            let stamps = self.gallery.source.map(|_| &self.gallery.source_stamps);
            let remote = self
                .gallery
                .album
                .as_ref()
                .filter(|album| album.current(self.source_profile()))
                .and_then(|album| album.grant(job.row.slot).ok())
                .map(|handle| (PathBuf::new(), Grant::Remote(handle)));
            let Some((path, grant)) = remote.or_else(|| {
                if self.gallery.album.is_some() {
                    return None;
                }
                self.inputs
                    .gallery_batch()
                    .items()
                    .get(job.row.slot)
                    .filter(|item| item.intent().can_play())
                    .and_then(|item| item.path())
                    .map(PathBuf::from)
                    .zip(Grant::for_slot(stamps, job.row.slot))
            }) else {
                if self
                    .gallery
                    .previews
                    .receive(&job, Err(Error::Open), window, cx)
                {
                    cx.notify();
                }
                continue;
            };
            let mount = self.gallery.mount.clone();
            let known = self
                .gallery
                .previews
                .tiles
                .get(job.row.id)
                .and_then(|tile| tile.revision);
            let done_tx = if job.row.video && !matches!(grant, Grant::Remote(_)) {
                let (tx, rx) = async_channel::bounded::<()>(1);
                self.gallery.previews.prune_drains();
                self.gallery.previews.drains.push(rx);
                Some(tx)
            } else {
                None
            };
            let worker_job = job.clone();
            let worker = cx.background_executor().spawn(async move {
                let _done = done_tx;
                read(worker_job, path, grant, known).await
            });
            cx.spawn_in(window, async move |weak, cx| {
                let result = worker.await;
                let _ = weak.update_in(cx, |view, window, cx| {
                    if !view.previews_enabled(window)
                        || view.gallery_stale()
                        || !view.gallery.mount.same(&mount)
                        || !mount.contains(job.index)
                    {
                        job.stop.cancel();
                    }
                    if view.gallery.previews.receive(&job, result, window, cx) {
                        cx.notify();
                    }
                    // A cancelled job also releases one slot to the latest viewport.
                    view.start_previews(window, cx);
                });
            })
            .detach();
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ArtSpec {
    pub width: f32,
    pub height: f32,
    /// Zero stands for a bare icon.
    pub radius: f32,
    pub current: bool,
    pub selected: bool,
}

impl Desktop {
    pub(super) fn gallery_art(&self, row: Row, glyph: Glyph, spec: ArtSpec, t: ThemeTokens) -> Div {
        let previews = &self.gallery.previews;
        let framed = spec.radius > 0.;
        let frame = div()
            .flex_none()
            .w(px(spec.width))
            .h(px(spec.height))
            .rounded(px(spec.radius))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .when(framed, |el| el.bg(t.hover));
        if row.pictured()
            && previews.owner.same(&self.gallery.mount)
            && previews.queue.verified(row.id)
            && let Some(tile) = previews.tiles.get(row.id)
        {
            return frame.child(
                img(tile.image.clone())
                    .size_full()
                    .rounded(px(spec.radius))
                    .object_fit(ObjectFit::Cover),
            );
        }
        if row.photo
            && previews.owner.same(&self.gallery.mount)
            && previews.queue.failure(row.id).is_some()
        {
            return frame
                .bg(t.danger_tint)
                .border_1()
                .border_color(t.danger)
                .text_color(t.danger)
                .child(kit::icons::render(
                    Glyph::Info,
                    if spec.height < 24. {
                        IconSize::Sm
                    } else {
                        IconSize::Md
                    },
                    t.danger,
                    t,
                ));
        }
        let icon_color = if spec.current {
            t.accent
        } else if spec.selected {
            t.text_muted
        } else {
            t.text_dim
        };
        frame.child(kit::icons::render_px(
            glyph,
            px(spec.height.min(if spec.height > 40. { 20. } else { 16. })),
            icon_color,
        ))
    }
}
