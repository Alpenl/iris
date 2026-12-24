//! Window-local queue summaries. A side effect carries an opaque, accounted
//! entry, never an installation ID or a cover grant supplied by the UI.

use std::sync::Arc;

use iris_api::v2::{Capability, ErrorCode, Id, source::PlaylistEntry};
use iris_core::{catalog::QueueItem, media_uri::MediaUri};
use iris_plugin_host::{Binding, PlaylistBudget};

use super::{CatalogVisit, CatalogVisitEntry, PluginController, queue_item_from_entry};

#[derive(Clone)]
pub struct QueuedSourceEntry(Arc<RetainedEntry>);

struct RetainedEntry {
    window: Id,
    context: Id,
    binding: Arc<Binding>,
    folder: Option<String>,
    entry: PlaylistEntry,
    _budget: PlaylistBudget,
}

impl PartialEq for QueuedSourceEntry {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for QueuedSourceEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueuedSourceEntry").finish_non_exhaustive()
    }
}

impl QueuedSourceEntry {
    fn admit(
        plugins: &PluginController,
        binding: &Arc<Binding>,
        folder: Option<String>,
        entry: PlaylistEntry,
    ) -> Result<Self, ErrorCode> {
        if !plugins.source_authorized(binding, &binding.installed.plugin_id, &entry.source_id) {
            return Err(ErrorCode::StaleHandle);
        }
        let mut budget = binding.playlist_budget()?;
        budget.charge(std::slice::from_ref(&entry))?;
        Ok(Self(Arc::new(RetainedEntry {
            window: plugins.window.window_id(),
            context: plugins.generation().context,
            binding: binding.clone(),
            folder,
            entry,
            _budget: budget,
        })))
    }

    pub(super) fn from_command(
        plugins: &PluginController,
        binding: &Arc<Binding>,
        entry: PlaylistEntry,
    ) -> Result<Self, ErrorCode> {
        plugins
            .window
            .precheck_capability(&binding.installed.plugin_id, Capability::ControlPlayback)?;
        Self::admit(plugins, binding, None, entry)
    }

    pub(crate) fn from_visit(
        plugins: &PluginController,
        visit: &CatalogVisit,
        row: &CatalogVisitEntry,
    ) -> Result<Self, ErrorCode> {
        if row.key.provider_installation_id != visit.provider_installation_id
            || row.key.source_id != visit.source_id
            || !row.entry.is_playable()
            || visit.page_leases.is_empty()
        {
            return Err(ErrorCode::StaleHandle);
        }
        let binding = plugins
            .window
            .list()
            .iter()
            .find(|p| p.id == visit.plugin_id && p.enabled)
            .and_then(|p| p.binding.as_ref())
            .filter(|b| {
                b.installed.installation_id == visit.provider_installation_id
                    && Some(b.installed.digest) == visit.provider_digest
            })
            .ok_or(ErrorCode::StaleHandle)?;
        Self::admit(
            plugins,
            binding,
            visit.folder_id.clone(),
            row.entry.as_playlist_entry(&visit.source_id),
        )
    }

    /// The browse row may be an alias. The stable playback URI and the
    /// provider's current row must agree before copying anything from the page.
    pub(crate) fn from_native(
        plugins: &PluginController,
        row: &MediaUri,
        target: &MediaUri,
    ) -> Result<Self, ErrorCode> {
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = row
        else {
            return Err(ErrorCode::InvalidArgument);
        };
        let binding = plugins
            .page_binding()
            .filter(|b| b.installed.plugin_id == *plugin_id)
            .ok_or(ErrorCode::StaleHandle)?;
        let entry = plugins
            .source_entry_for_plugin(plugin_id, source_id, entry_id)
            .filter(|e| {
                e.is_playable()
                    && matches!(
                        target,
                        MediaUri::Plugin { plugin_id: pid, source_id: sid, entry_id: id }
                            if pid == plugin_id && sid == source_id && id == e.playback_id()
                    )
            })
            .ok_or(ErrorCode::StaleHandle)?;
        let page = plugins.pages().first().ok_or(ErrorCode::StaleHandle)?;
        Self::admit(
            plugins,
            binding,
            page.page.folder_id.clone(),
            entry.as_playlist_entry(source_id),
        )
    }

    pub(crate) fn item(&self) -> QueueItem {
        queue_item_from_entry(&self.0.binding.installed.plugin_id, &self.0.entry)
    }

    pub(crate) fn live(&self, plugins: &PluginController) -> bool {
        let data = &self.0;
        data.window == plugins.window.window_id()
            && data.context == plugins.generation().context
            && plugins
                .window
                .list()
                .iter()
                .filter_map(|info| info.binding.as_ref())
                .any(|live| Arc::ptr_eq(live, &data.binding))
            && plugins.source_authorized(
                &data.binding,
                &data.binding.installed.plugin_id,
                &data.entry.source_id,
            )
    }

    pub(crate) fn can_control(&self, plugins: &PluginController) -> bool {
        self.live(plugins)
            && plugins
                .window
                .precheck_capability(
                    &self.0.binding.installed.plugin_id,
                    Capability::ControlPlayback,
                )
                .is_ok()
    }

    pub(crate) fn metadata(
        &self,
        plugins: &PluginController,
        uri: &MediaUri,
    ) -> Option<(&PlaylistEntry, Option<&str>)> {
        let data = &self.0;
        let MediaUri::Plugin {
            plugin_id,
            source_id,
            entry_id,
        } = uri
        else {
            return None;
        };
        (*plugin_id == data.binding.installed.plugin_id
            && *source_id == data.entry.source_id
            && *entry_id == data.entry.entry_id
            && self.live(plugins))
        .then_some((&data.entry, data.folder.as_deref()))
    }
}
