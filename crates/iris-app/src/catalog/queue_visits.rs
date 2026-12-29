//! Window-only, installation-scoped metadata for explicit queue entries.
//! Only stable QueueItem fields ever cross the queue persistence boundary.

use std::collections::HashMap;

use iris_api::v2::{ErrorCode, source::PlaylistEntry};
use iris_core::catalog::QueueItem;
use iris_core::media_uri::MediaUri;

use super::{CatalogController, QueueReplaceError};
use crate::plugins::{CatalogEntryKey, CatalogVisit, PluginController, QueuedSourceEntry};

fn validated_visit(plugins: &PluginController, id: u64) -> Result<&CatalogVisit, ErrorCode> {
    let visit = plugins
        .catalog_visits
        .visit(id)
        .ok_or(ErrorCode::StaleHandle)?;
    let digest = visit.provider_digest.ok_or(ErrorCode::StaleHandle)?;
    let first = visit.entries.first().ok_or(ErrorCode::StaleHandle)?;
    if !visit.can_use_entries()
        || !plugins.group_provider_live(&visit.plugin_id, &first.key, digest)
    {
        return Err(ErrorCode::StaleHandle);
    }
    Ok(visit)
}

impl CatalogController {
    pub(crate) fn queue_visit_entry(
        &mut self,
        plugins: &PluginController,
        visit: u64,
        key: &CatalogEntryKey,
        play_next: bool,
        current: Option<&MediaUri>,
    ) -> Result<(), ErrorCode> {
        let visit = validated_visit(plugins, visit)?;
        let row = visit.find_entry(key).ok_or(ErrorCode::StaleHandle)?;
        let entry = QueuedSourceEntry::from_visit(plugins, visit, row)?;
        self.enqueue_source(entry, play_next, current);
        Ok(())
    }

    pub(crate) fn apply_plugin_queue_add(
        &mut self,
        plugins: &PluginController,
        mut entries: Vec<QueuedSourceEntry>,
        play_next: bool,
        current: Option<&MediaUri>,
    ) -> bool {
        if entries.is_empty() || entries.iter().any(|entry| !entry.can_control(plugins)) {
            return false;
        }
        // Repeated insert-next calls share an anchor, so issue them back to front.
        if play_next {
            entries.reverse();
        }
        for entry in entries {
            self.enqueue_source(entry, play_next, current);
        }
        true
    }

    fn enqueue_source(
        &mut self,
        metadata: QueuedSourceEntry,
        play_next: bool,
        current: Option<&MediaUri>,
    ) {
        let item = metadata.item();
        let uri = item.uri.clone();
        let added = if play_next {
            // An existing URI only changes position. Keep its row, folder and
            // scoped summary together even when the new alias has richer data.
            let before = self.queue.len();
            self.insert_queue_next(current, item);
            self.queue.len() > before
        } else {
            self.push_queue_item(item)
        };
        if added {
            self.queue_metadata.insert(uri, metadata);
        }
    }

    pub(crate) fn replace_queue_from_visit(
        &mut self,
        plugins: &PluginController,
        visit: u64,
        expected: u64,
    ) -> Result<usize, ErrorCode> {
        let visit = validated_visit(plugins, visit)?;
        if !visit.queue_replace_ready() || self.queue.revision() != expected {
            return Err(ErrorCode::StaleHandle);
        }
        let mut items = Vec::new();
        let mut metadata = HashMap::new();
        for row in visit.entries.iter().filter(|row| row.entry.is_playable()) {
            let grant = QueuedSourceEntry::from_visit(plugins, visit, row)?;
            let item = grant.item();
            // Distinct source occurrences intentionally collapse to the first
            // stable URI only when the user chooses the explicit manual queue.
            if let std::collections::hash_map::Entry::Vacant(slot) =
                metadata.entry(item.uri.clone())
            {
                slot.insert(grant);
                items.push(item);
            }
        }
        let count = self
            .replace_queue_checked(expected, items)
            .map_err(|err| match err {
                QueueReplaceError::Stale => ErrorCode::StaleHandle,
                QueueReplaceError::Empty => ErrorCode::InvalidArgument,
                QueueReplaceError::Store(_) => ErrorCode::Internal,
            })?;
        self.queue_metadata = metadata;
        Ok(count)
    }

    pub(crate) fn insert_catalog_queue_item(
        &mut self,
        plugins: &PluginController,
        item: QueueItem,
        row: &MediaUri,
        before: Option<&MediaUri>,
        idle: bool,
    ) -> (usize, Option<QueueItem>) {
        let plugin = matches!(item.uri, MediaUri::Plugin { .. });
        if self.visible_source().is_none() {
            // A refresh can mark a favorite missing during a drag. A local
            // playlist can also supply rows outside the visible favorites.
            let saved = self.item_by_row_uri(row);
            if plugin || saved.is_some() {
                let Some(saved) = saved
                    .filter(|saved| saved.uri == item.uri)
                    .and_then(QueueItem::from_catalog_item)
                else {
                    return (0, None);
                };
                return self.insert_queue_items(vec![saved], before, idle);
            }
        }
        if !plugin {
            return self.insert_queue_items(vec![item], before, idle);
        }
        let Ok(entry) = QueuedSourceEntry::from_native(plugins, row, &item.uri) else {
            return (0, None);
        };
        let result = self.insert_queue_items(vec![entry.item()], before, idle);
        if result.0 > 0 {
            self.queue_metadata.insert(item.uri, entry);
        }
        result
    }

    pub(crate) fn queue_visit_metadata(
        &self,
        plugins: &PluginController,
        uri: &MediaUri,
    ) -> Option<(&PlaylistEntry, Option<&str>)> {
        self.queue_metadata.get(uri)?.metadata(plugins, uri)
    }

    pub(crate) fn queue_intent(
        &self,
        plugins: &PluginController,
        uri: &MediaUri,
        replay: Option<crate::playback::QueueReplay>,
        manual: bool,
    ) -> (crate::plugins::ResolveIntent, Option<String>) {
        // A history selection must not inherit the grant of a live alias.
        let metadata = match replay {
            Some(target) => self.queue_played[target.index].metadata.as_ref(),
            None => self.queue_metadata.get(uri),
        };
        let (entry_variants, entry, folder) = metadata
            .and_then(|grant| {
                let (item, folder) = grant.metadata(plugins, uri)?;
                Some((
                    item.variants.clone(),
                    Some(grant.clone()),
                    folder.map(str::to_owned),
                ))
            })
            .unwrap_or_default();
        let intent = crate::plugins::ResolveIntent {
            origin: crate::plugins::PlaybackOrigin::Queue {
                interrupted: !manual && self.retains_interrupted_source(uri, replay),
                entry,
                replay,
            },
            entry_variants,
            ..Default::default()
        };
        (intent, folder)
    }

    pub(super) fn retained_queue_rows(
        &mut self,
    ) -> impl Iterator<Item = &mut super::PlayedQueueItem> {
        let removed = self
            .queue_return
            .as_mut()
            .and_then(|ret| ret.removed.as_mut());
        self.queue_played.iter_mut().chain(removed)
    }

    pub(crate) fn reconcile_queue_metadata(&mut self, plugins: &PluginController) {
        let before = self.queue_metadata.len();
        self.queue_metadata.retain(|_, grant| grant.live(plugins));
        let mut changed = before != self.queue_metadata.len();
        for played in self.retained_queue_rows() {
            if played
                .metadata
                .as_ref()
                .is_some_and(|grant| !grant.live(plugins))
            {
                played.metadata = None;
                changed = true;
            }
        }
        if changed {
            self.queue.invalidate_rows();
        }
    }
}
