use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use gpui::{App, Context, Entity, RenderImage};
use iris_api::RemoteResource;
use iris_api::v2::Id;
use iris_app::{AppModel, CatalogEntryKey, CoverRequest, ThumbnailCache};
use iris_core::media_uri::MediaUri;

use super::super::WindowShell;

type CoverSurface = Option<(Id, String)>;

#[derive(Default)]
pub(super) struct CoverFrames {
    surface: CoverSurface,
    visible: HashMap<CoverSurface, Vec<VisibleCover>>,
}

enum VisibleCover {
    Playback(Option<usize>),
    Queue(MediaUri),
    Visit(u64, CatalogEntryKey),
}

impl VisibleCover {
    fn request<'a>(
        &self,
        app: &'a AppModel,
        cache: &ThumbnailCache<Arc<RenderImage>>,
    ) -> Option<CoverRequest<'a>> {
        match self {
            Self::Playback(index) => {
                cache.playback_cover(app.plugins(), *index, app.privacy_epoch())
            }
            Self::Queue(uri) => cache.queue_cover(
                app.plugins(),
                uri,
                app.queue_visit_metadata(uri)?,
                app.privacy_epoch(),
            ),
            Self::Visit(id, key) => cache.visit_cover(app.plugins(), *id, key, app.privacy_epoch()),
        }
    }
}

impl WindowShell {
    /// Render collects references only. Start requests after the frame, once the
    /// set of consumers across the main and all auxiliary windows is known.
    pub(in crate::ui) fn begin_cover_frame(
        model: &Entity<Self>,
        surface: CoverSurface,
        cx: &mut App,
    ) {
        let shell = model.read(cx);
        let mut frames = shell.plugin_ui.covers.borrow_mut();
        frames.visible.retain(|key, _| {
            key.as_ref().is_none_or(|(id, target)| {
                shell.app.active_custom_workbench().is_some_and(|wb| {
                    wb.workbench_instance_id == *id && wb.auxiliary_open.contains(target)
                })
            })
        });
        frames.visible.entry(surface.clone()).or_default().clear();
        frames.surface = surface;
        drop(frames);
        let weak = model.downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |shell, cx| shell.sync_visible_covers(cx));
        });
    }

    pub(in crate::ui) fn plugin_playback_cover(
        &self,
        index: Option<usize>,
    ) -> Option<Arc<RenderImage>> {
        self.visible_cover(VisibleCover::Playback(index))
    }

    pub(in crate::ui) fn plugin_queue_cover(&self, uri: &MediaUri) -> Option<Arc<RenderImage>> {
        self.visible_cover(VisibleCover::Queue(uri.clone()))
    }

    pub(in crate::ui) fn plugin_visit_cover(
        &self,
        id: u64,
        key: CatalogEntryKey,
    ) -> Option<Arc<RenderImage>> {
        self.visible_cover(VisibleCover::Visit(id, key))
    }

    fn visible_cover(&self, usage: VisibleCover) -> Option<Arc<RenderImage>> {
        let cache = &self.plugin_ui.thumbnails;
        let request = usage.request(&self.app, cache)?;
        let mut frames = self.plugin_ui.covers.borrow_mut();
        let surface = frames.surface.clone();
        frames.visible.entry(surface).or_default().push(usage);
        cache.cached_cover(&request).cloned()
    }

    fn sync_visible_covers(&mut self, cx: &mut Context<Self>) {
        let frames = self.plugin_ui.covers.borrow();
        let mut visible: Vec<_> = frames.visible.values().flatten().collect();
        visible.sort_by_key(|usage| !matches!(usage, VisibleCover::Playback(None)));
        let cache = &mut self.plugin_ui.thumbnails;
        let requests = visible
            .into_iter()
            .filter_map(|usage| usage.request(&self.app, cache))
            .collect();
        drop(frames);
        for request in cache.select_visible_covers(requests) {
            let Some(started) = cache.begin_cover_fetch(
                self.app.plugins(),
                request,
                Instant::now(),
                crate::platform::decode_remote_thumbnail,
            ) else {
                continue;
            };
            cx.spawn(async move |this, cx| {
                let result = started.rx.await;
                let _ = this.update(cx, |this, cx| {
                    let cache = &mut this.plugin_ui.thumbnails;
                    // A visit can close while another surface still wants the
                    // same image. Recheck the live consumers of this exact key.
                    let current = this
                        .plugin_ui
                        .covers
                        .borrow()
                        .visible
                        .values()
                        .flatten()
                        .filter_map(|usage| usage.request(&this.app, cache))
                        .find(|request| request.key() == started.key.thumb_key());
                    if cache.finish_cover_fetch(
                        current.as_ref(),
                        &started.binding,
                        started.key,
                        result,
                        Instant::now(),
                    ) {
                        this.notify_ui(cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Side-effect-free lookup of a decoded remote plugin thumbnail from cache.
    pub(in crate::ui) fn cached_plugin_thumbnail(
        &self,
        uri: &MediaUri,
    ) -> Option<Arc<RenderImage>> {
        self.plugin_ui
            .thumbnails
            .cached(self.app.plugins(), uri)
            .cloned()
    }

    /// Side-effect-free check whether `uri` is eligible to schedule a remote thumbnail fetch.
    pub(in crate::ui) fn needs_plugin_thumbnail(&self, uri: &MediaUri) -> bool {
        self.plugin_ui
            .thumbnails
            .needs_fetch(self.app.plugins(), uri, Instant::now())
    }

    /// Schedules bounded background fetches for uncached visible remote thumbnails post-frame.
    pub(in crate::ui) fn request_plugin_thumbnails(
        &mut self,
        uris: Vec<MediaUri>,
        cx: &mut Context<Self>,
    ) {
        for uri in uris {
            self.start_plugin_thumbnail(&uri, cx);
        }
    }

    fn start_plugin_thumbnail(&mut self, uri: &MediaUri, cx: &mut Context<Self>) {
        let Some(started) = self.plugin_ui.thumbnails.begin_fetch(
            self.app.plugins(),
            uri,
            Instant::now(),
            crate::platform::decode_remote_thumbnail,
        ) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = started.rx.await;
            let _ = this.update(cx, |this, cx| {
                if this.plugin_ui.thumbnails.finish_fetch(
                    this.app.plugins(),
                    &started.plugin_id,
                    started.view,
                    &started.binding,
                    started.generation,
                    started.key,
                    result,
                    Instant::now(),
                ) {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
    }

    /// Side-effect-free lookup of a decoded `Widget::ListItem` thumbnail from cache.
    pub(in crate::ui) fn cached_widget_thumbnail(
        &self,
        plugin_id: &str,
        resource: &RemoteResource,
    ) -> Option<Arc<RenderImage>> {
        self.plugin_ui
            .thumbnails
            .cached_widget(self.app.plugins(), plugin_id, resource)
            .cloned()
    }

    /// Side-effect-free check whether a `Widget::ListItem` thumbnail is eligible to fetch.
    pub(in crate::ui) fn needs_widget_thumbnail(
        &self,
        plugin_id: &str,
        resource: &RemoteResource,
    ) -> bool {
        self.plugin_ui.thumbnails.needs_widget_fetch(
            self.app.plugins(),
            plugin_id,
            resource,
            Instant::now(),
        )
    }

    /// Schedules bounded background fetches for uncached visible `Widget::ListItem` thumbnails post-frame.
    pub(in crate::ui) fn request_widget_thumbnails(
        &mut self,
        requests: Vec<(String, RemoteResource)>,
        cx: &mut Context<Self>,
    ) {
        for (plugin_id, resource) in requests {
            self.start_widget_thumbnail(&plugin_id, resource, cx);
        }
    }

    fn start_widget_thumbnail(
        &mut self,
        plugin_id: &str,
        resource: RemoteResource,
        cx: &mut Context<Self>,
    ) {
        let Some(started) = self.plugin_ui.thumbnails.begin_widget_fetch(
            self.app.plugins(),
            plugin_id,
            resource,
            Instant::now(),
            crate::platform::decode_remote_thumbnail,
        ) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = started.rx.await;
            let _ = this.update(cx, |this, cx| {
                if this.plugin_ui.thumbnails.finish_widget_fetch(
                    this.app.plugins(),
                    &started.binding,
                    started.generation,
                    started.key,
                    result,
                    Instant::now(),
                ) {
                    this.notify_ui(cx);
                }
            });
        })
        .detach();
    }
}
