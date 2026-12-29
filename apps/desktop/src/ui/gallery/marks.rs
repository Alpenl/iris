//! A projection of the current, already authorized library source. Only row
//! identities go back to the gallery. No path lookup or plugin is involved.
use super::{Desktop, Filter, Panel, Rows, local};
use crate::{profile::ProfileClient, ui::kit::Appearance};
use gpui::{App, Context, Window};
use iris_app::{playlist::SourceBrowser, resume::MediaKey};
use iris_base::rt::CancelToken;
use iris_data::db::DbError;
use iris_plugin_host::culling::{PhotoColorFilter, PhotoFilter, PhotoRatingFilter};
use std::collections::HashSet;

mod controls;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Criteria {
    rating: PhotoRatingFilter,
    color: PhotoColorFilter,
    rejected: Option<bool>,
}

#[derive(Default)]
pub(super) struct State {
    criteria: Criteria,
    pending: Option<CancelToken>,
    failed: bool,
}

impl State {
    pub(super) fn active(&self) -> bool {
        self.criteria != Criteria::default()
    }

    fn owns(&self, token: &CancelToken) -> bool {
        !token.is_cancelled() && self.pending.as_ref().is_some_and(|p| p.same_token(token))
    }

    pub(super) fn empty_label(&self, a: Appearance) -> &'static str {
        if self.pending.is_some() {
            a.label("正在筛选照片…", "Filtering photos…")
        } else if self.failed {
            a.label(
                "无法读取标记。选择“图片”清除筛选后重试。",
                "Could not read marks. Choose Photos to clear filters and try again.",
            )
        } else {
            a.label(
                "没有符合标记的照片。选择“图片”清除筛选。",
                "No matching photos. Choose Photos to clear filters.",
            )
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if let Some(stop) = self.pending.take() {
            stop.cancel();
        }
    }
}

fn candidates(
    rows: &Rows,
    source: local::Source,
    browser: &SourceBrowser,
) -> Option<Vec<(u64, MediaKey)>> {
    rows.photos()
        .map(|row| Some((row.id, source.selected(browser, row)?.media())))
        .collect()
}

/// Yield the shared profile writer between bounded groups. A committed edit
/// invalidates the whole in-flight read, including groups already received.
async fn matching(
    client: ProfileClient,
    photos: Vec<(u64, MediaKey)>,
    criteria: Criteria,
    stop: CancelToken,
) -> Result<HashSet<u64>, DbError> {
    let owner = (client.profile_id(), client.session_id());
    let filter = PhotoFilter {
        rating: criteria.rating,
        color: criteria.color,
        hide_rejected: criteria.rejected == Some(false),
    };
    let mut ids = HashSet::new();
    for group in photos.chunks(64) {
        if stop.is_cancelled() {
            return Err(DbError::Stale);
        }
        let entries = group.to_vec();
        let guard = stop.clone();
        let result = client
            .submit(move |db| {
                if owner != (db.profile_id(), db.session_id()) {
                    return Err(DbError::Stale);
                }
                let mut included = Vec::new();
                for (id, media) in entries {
                    if guard.is_cancelled() {
                        return Err(DbError::Stale);
                    }
                    let marks = db.photo_marks(media)?.value();
                    if filter.matches(marks)
                        && (criteria.rejected != Some(true) || marks.rejected())
                    {
                        included.push(id);
                    }
                }
                Ok(included)
            })
            .map_err(|_| DbError::Busy)?
            .recv()
            .await
            .map_err(|_| DbError::Storage)??;
        ids.extend(result);
    }
    Ok(ids)
}

impl Desktop {
    pub(super) fn mark_filters_available(&self) -> bool {
        self.gallery.source.is_some()
            && self.gallery.rows.source_has_photos
            && !self.gallery_stale()
    }

    fn project_marks(
        &mut self,
        ids: Option<&HashSet<u64>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gallery = &mut self.gallery;
        let return_to_list = gallery.retry_focused(window)
            || gallery
                .panel
                .as_ref()
                .is_some_and(|p| p.controls[9].is_focused(window));
        gallery.cancel_drag(cx);
        gallery.slides.reset_span();
        gallery.refresh_slideshow_buttons(window, cx);
        gallery.previews.suspend(window);
        let top = gallery.top();
        let offset = match ids {
            Some(matching) => gallery.rows.filter_marked(matching, top),
            None => gallery.rows.filter_to(Filter::Photos, top),
        };
        gallery.restore(offset);
        if return_to_list {
            gallery.focus_list(window, cx);
        }
        if let Some(cursor) = gallery.rows.cursor
            && gallery.panel.as_ref().is_some_and(|p| {
                p.list.is_focused(window) || p.mark_buttons.iter().any(|f| f.is_focused(window))
            })
        {
            gallery
                .scroll
                .scroll_to_item(cursor, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn filter_marks(&mut self, criteria: Criteria, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mark_filters_available() {
            return;
        }
        self.stop_slideshow(window, cx);
        self.gallery.marks = State::default();
        if criteria == Criteria::default() {
            self.project_marks(None, window, cx);
            return;
        }
        let (Some(source), Some(browser), Some(client)) = (
            self.gallery.source,
            self.inputs.gallery_source(),
            self.profile.clone(),
        ) else {
            return;
        };
        let photos = candidates(&self.gallery.rows, source, browser);
        self.gallery.marks.criteria = criteria;
        let Some(photos) = photos else {
            self.gallery.marks.failed = true;
            self.project_marks(Some(&HashSet::new()), window, cx);
            return;
        };
        let token = CancelToken::new();
        self.gallery.marks.pending = Some(token.clone());
        // Never permit an old row to open under a different visible filter.
        self.project_marks(Some(&HashSet::new()), window, cx);
        cx.spawn_in(window, async move |view, cx| {
            let result = matching(client, photos, criteria, token.clone()).await;
            let _ = view.update_in(cx, |view, window, cx| {
                if !view.gallery.marks.owns(&token)
                    || view.gallery.source != Some(source)
                    || view.gallery_stale()
                {
                    return;
                }
                view.gallery.marks.pending = None;
                view.gallery.marks.failed = result.is_err();
                view.project_marks(Some(&result.unwrap_or_default()), window, cx);
            });
        })
        .detach();
    }

    /// Send only an invalidation. A late notification always rereads the
    /// current committed marks and cannot undo a newer edit in another window.
    pub(in crate::ui) fn gallery_marks_changed(cx: &mut App, session: u64, media: MediaKey) {
        for handle in cx
            .windows()
            .into_iter()
            .filter_map(|h| h.downcast::<Desktop>())
        {
            let _ = handle.update(cx, |view, window, cx| {
                if !view.gallery.marks.active()
                    || !view.mark_filters_available()
                    || !view.profile.as_ref().is_some_and(|p| {
                        p.session_id() == session && p.profile_id() == media.profile.0
                    })
                {
                    return;
                }
                let (Some(source), Some(browser)) =
                    (view.gallery.source, view.inputs.gallery_source())
                else {
                    return;
                };
                if view.gallery.rows.photos().any(|row| {
                    source
                        .selected(browser, row)
                        .is_some_and(|r| r.media() == media)
                }) {
                    view.filter_marks(view.gallery.marks.criteria, window, cx);
                }
            });
        }
    }
}
