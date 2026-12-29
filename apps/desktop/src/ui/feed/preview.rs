//! Only an explicitly expanded row requests a waveform. The job belongs to
//! this opening of this pane, even if the same post is expanded again later.
use super::{Desktop, Panel, clip, signal};
use gpui::{Context, ListState, RenderImage, Task, Window, canvas, prelude::*};
use iris_app::{
    feed::{Locator, Row},
    resources::ReadPurpose,
};
use iris_base::rt::CancelToken;
use std::sync::Arc;

pub(super) struct Preview {
    target: Locator,
    owner: CancelToken,
    image: Option<Arc<RenderImage>>,
    _task: Task<()>,
}

impl Drop for Preview {
    fn drop(&mut self) {
        self.owner.cancel();
    }
}

impl Preview {
    pub(super) fn for_row(&self, row: Row) -> Option<(Arc<RenderImage>, &'static str)> {
        if self.owner.is_cancelled()
            || self.target.occurrence != row.occurrence
            || self.target.post != row.post
            || !row.attachments.contains(&self.target.attachment)
        {
            return None;
        }
        let name = if self.target.attachment.object.is_multiple_of(2) {
            "A"
        } else {
            "B"
        };
        Some((self.image.clone()?, name))
    }
}

fn pixels(target: Locator, owner: &CancelToken) -> Option<image::RgbaImage> {
    let reader = clip::pulse_reader(target.attachment, ReadPurpose::Preview, owner)?;
    let bytes = reader
        .read_at(0, usize::try_from(reader.size()).ok()?)
        .ok()?;
    let chart = signal::waveform(&bytes)?;
    reader.check().ok()?;
    image::RgbaImage::from_raw(signal::WIDTH as u32, signal::HEIGHT as u32, chart)
}

fn on_screen(list: &ListState, index: usize) -> Option<bool> {
    Some(!list.item_is_above_viewport(index)? && !list.item_is_below_viewport(index)?)
}

impl Panel {
    /// Run after the list lays out its visible cells. A row constructed
    /// only for GPUI's offscreen measurements must not request an image.
    pub(super) fn watch_preview(
        &self,
        lane: usize,
        index: usize,
        cx: &Context<Desktop>,
    ) -> impl IntoElement + use<> {
        let list = self.lists[lane].clone();
        let active = self.previews[lane].is_some();
        let panel = self.owner.clone();
        let version = self.reading.source.version();
        let weak = cx.weak_entity();
        canvas(
            |_, _, _| (),
            move |_, (), window, cx| {
                if !panel.is_cancelled() && on_screen(&list, index).unwrap_or(false) != active {
                    window.defer(cx, move |window, cx| {
                        let _ = weak.update(cx, |host, cx| {
                            if !host.feed_live() {
                                return;
                            }
                            let Some(p) = &mut host.feed else { return };
                            if !p.owner.same_token(&panel)
                                || p.reading.source.version() != version
                                || p.reading.views[lane].expanded
                                    != p.reading.source.rows().get(index).map(|row| row.occurrence)
                            {
                                return;
                            }
                            if on_screen(&list, index) == Some(true) {
                                host.sync_feed_previews(window, cx);
                            } else {
                                p.retire_preview(lane, window);
                            }
                        });
                    });
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    pub(super) fn retire_preview(&mut self, lane: usize, window: &mut Window) {
        if let Some(mut old) = self.previews[lane].take()
            && let Some(image) = old.image.take()
        {
            let _ = window.drop_image(image);
            if let Some(index) = self.reading.source.index(old.target.occurrence) {
                self.lists[lane].remeasure_items(index..index + 1);
            }
        }
    }
}

impl Desktop {
    pub(super) fn sync_feed_previews(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.feed_live() {
            return;
        }
        let Some(panel) = &mut self.feed else { return };
        for lane in 0..panel.previews.len() {
            let mounted = lane < panel.count() && panel.editor.is_none();
            let view = &panel.reading.views[lane];
            let source = &panel.reading.source;
            let visible = view
                .expanded
                .and_then(|id| source.index(id))
                .and_then(|index| on_screen(&panel.lists[lane], index));
            if mounted
                && visible != Some(false)
                && panel.previews[lane].as_ref().is_some_and(|job| {
                    !job.owner.is_cancelled() && view.preview_index(source, job.target).is_some()
                })
            {
                continue;
            }
            let desired = (mounted && visible == Some(true))
                .then(|| view.expanded_locator(source))
                .flatten();
            panel.retire_preview(lane, window);
            let Some(target) = desired else { continue };
            let Ok(owner) = panel.owner.child() else {
                continue;
            };
            let token = owner.clone();
            let worker = cx
                .background_executor()
                .spawn(async move { pixels(target, &token) });
            let pending = owner.clone();
            let task = cx.spawn(async move |weak, cx| {
                let result = worker.await;
                let _ = weak.update(cx, |host, cx| {
                    if pending.is_cancelled() || !host.feed_live() {
                        return;
                    }
                    let Some(p) = &mut host.feed else { return };
                    if lane >= p.count() || p.editor.is_some() {
                        return;
                    }
                    let Some(index) =
                        p.reading.views[lane].preview_index(&p.reading.source, target)
                    else {
                        return;
                    };
                    let Some(job) = p.previews[lane]
                        .as_mut()
                        .filter(|job| job.owner.same_token(&pending))
                    else {
                        return;
                    };
                    let Some(bitmap) = result else {
                        p.status = Some(host.appearance.label(
                            "波形暂不可用，请收起后再展开。",
                            "Waveform unavailable. Collapse and expand to retry.",
                        ));
                        cx.notify();
                        return;
                    };
                    job.image = Some(Arc::new(RenderImage::new([image::Frame::new(bitmap)])));
                    // The reader may have scrolled or prepended rows since
                    // the request. Anchor to what is on screen *now*.
                    p.capture();
                    p.lists[lane].remeasure_items(index..index + 1);
                    cx.notify();
                });
            });
            panel.previews[lane] = Some(Preview {
                target,
                owner,
                image: None,
                _task: task,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iris_app::feed::{Feed, View};

    #[test]
    fn preview_is_ephemeral_and_retiring_the_pane_revokes_this_read() {
        let feed = Feed::new(1, 2);
        let mut view = View::new(&feed);
        view.expanded = Some(view.selected());
        let target = view.expanded_locator(&feed).unwrap();
        let pane = CancelToken::new();
        let owner = pane.child().unwrap();
        let reader = clip::pulse_reader(target.attachment, ReadPurpose::Preview, &owner).unwrap();
        assert_eq!(*reader.identity(), target.attachment);
        assert_eq!(reader.purpose(), ReadPurpose::Preview);
        assert!(!reader.cacheable());
        assert_eq!(reader.range(), 0..reader.size());
        let image = pixels(target, &owner).unwrap();
        assert_eq!(
            image.dimensions(),
            (signal::WIDTH as u32, signal::HEIGHT as u32)
        );
        pane.cancel();
        assert!(reader.check().is_err());
        assert!(pixels(target, &owner).is_none());
    }
}
