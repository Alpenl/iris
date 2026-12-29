//! Use the same profile index as the gallery. Browsing is read-only. Only
//! the object explicitly marked by the user is entered into the index.
use super::Desktop;
use gpui::Context;
use iris_app::{
    feed::{Feed, Mark},
    resources::ResourceId,
};
use iris_data::library::LibraryIndex;
use std::collections::HashSet;

impl Desktop {
    pub(super) fn feed_favorites(
        &mut self,
        change: Option<(ResourceId, bool)>,
        cx: &mut Context<Self>,
    ) {
        if !self.feed_live() {
            return;
        }
        let Some(client) = &self.profile else { return };
        let Some(panel) = &mut self.feed else { return };
        if panel.saving {
            if change.is_some() {
                panel.status = Some(self.appearance.label(
                    "正在更新收藏，请稍后重试",
                    "Updating favorites. Try again shortly.",
                ));
                cx.notify();
            }
            return;
        }
        let session = client.session_id();
        let owner = panel.owner.clone();
        let active = owner.clone();
        let update = if let Some((id, on)) = change {
            let Some(row) = panel
                .reading
                .source
                .rows()
                .iter()
                .find(|row| row.post == id || row.attachments.contains(&id))
            else {
                return;
            };
            let title = if row.post == id {
                row.caption()
            } else {
                format!(
                    "{} · 测试脉冲 {}",
                    row.caption(),
                    if id.object.is_multiple_of(2) {
                        "A"
                    } else {
                        "B"
                    }
                )
            };
            Some((id, on, title))
        } else {
            None
        };
        let pending = client.submit(move |db| {
            if active.is_cancelled() || db.session_id() != session {
                return None;
            }
            let mut index = LibraryIndex::open(db).ok()?;
            if let Some((id, on, title)) = update {
                if active.is_cancelled() || id.profile != db.profile_id() {
                    return None;
                }
                let existing = index
                    .view()
                    .entries()
                    .find(|e| Feed::object(&e.location) == Some(id.object))
                    .map(|e| e.key);
                let key = match existing {
                    Some(key) if key.revision.0 == id.revision => key,
                    None if on => index.observe_remote(db, index.revision(), id, title).ok()?,
                    _ => return None,
                };
                index
                    .mark(db, index.revision(), key, Mark::Favorite(on))
                    .ok()?;
            }
            Some(
                index
                    .view()
                    .entries()
                    .filter(|e| e.favorite)
                    .filter_map(|e| Feed::object(&e.location))
                    .collect::<HashSet<_>>(),
            )
        });
        panel.saving = true;
        cx.spawn(async move |view, cx| {
            let result = match pending {
                Ok(job) => job.recv().await.ok().flatten(),
                Err(_) => None,
            };
            let _ = view.update(cx, |view, cx| {
                if !view.feed_live() {
                    return;
                }
                let Some(panel) = view.feed.as_mut().filter(|p| p.owner.same_token(&owner)) else {
                    return;
                };
                panel.saving = false;
                if let Some(next) = result {
                    panel.favorites = next;
                    if change.is_some() {
                        panel.status =
                            Some(view.appearance.label("收藏已更新", "Favorites updated"));
                    }
                } else {
                    panel.status = Some(view.appearance.label(
                        "无法读取或保存收藏，原选择已保留",
                        "Unable to read or save favorites. Kept your selection.",
                    ));
                }
                cx.notify();
            });
        })
        .detach();
    }
}
