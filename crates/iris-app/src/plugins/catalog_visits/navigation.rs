//! A page action is checked against its issuing workbench and container before
//! allocating a visit. Only the resulting real histories retain catalog state.
use super::*;
use crate::plugins::{ActiveCustomWorkbench, WorkbenchPageEntry, WorkbenchPages};
use iris_api::{CatalogSource, SourceEntryKind, v2::Capability};
use iris_plugin_host::PluginStatus;

/// A mounted component has an independent lifetime and navigation tree.
pub struct WorkbenchPageMount<'a> {
    pub generation: u64,
    pub host_path: &'a str,
    pub pages: &'a mut WorkbenchPages,
}

pub struct WorkbenchPageTarget<'a> {
    pub instance: Id,
    pub path: Option<&'a str>,
    pub page: Option<&'a str>,
    pub mount: Option<WorkbenchPageMount<'a>>,
}

/// Input from a painted control, never a writable visit or a proposed history.
pub enum WorkbenchNavigation<'a> {
    Fixed {
        plugin: &'a str,
        source: &'a CatalogSource,
    },
    Browse {
        plugin: &'a str,
        source: &'a str,
        installation: &'a str,
        fixed: Option<u64>,
        destination: &'a str,
    },
    OpenEntry {
        row: &'a CatalogEntryTarget,
        destination: Option<&'a str>,
    },
    /// Playback was submitted separately. History must never replay it.
    ShowEntry {
        row: &'a CatalogEntryTarget,
        destination: &'a str,
    },
    Search {
        visit: u64,
        query: &'a str,
        destination: &'a str,
    },
    Filter {
        origin: &'a NewCatalogVisit,
        field: &'a str,
        value: &'a str,
    },
    Sibling {
        visit: u64,
        generation: u64,
        index: usize,
    },
    Page(&'a str),
    Activate(u64),
    Back,
    Forward,
    RevealViewport,
    Episode {
        visit: u64,
        generation: u64,
        segment: Option<u32>,
        jump: Option<u32>,
    },
    Retry {
        visit: u64,
        generation: u64,
    },
    More {
        visit: u64,
        generation: u64,
        cursor: &'a str,
    },
}

#[derive(Default)]
pub struct WorkbenchNavigationOutcome {
    pub page_changed: bool,
    pub focus: Option<(u64, CatalogEntryKey)>,
    pub plugins: PluginBatchOutcome,
}

impl CatalogVisit {
    pub(super) fn owned_by(
        &self,
        mount: Option<u64>,
        path: Option<&str>,
        page: Option<&str>,
    ) -> bool {
        self.mount == mount
            && self
                .fixed_owner
                .as_ref()
                .map(|(p, id)| (p.as_str(), id.as_str()))
                == path.zip(page)
    }

    pub fn is_workbench_tab(&self) -> bool {
        self.mount.is_none() && self.fixed.is_none()
    }

    fn referenced_by(&self, path: &str, entry: &WorkbenchPageEntry) -> bool {
        // A parent may remember a row from a nested page. The child owns
        // that visit; a focus bookmark alone cannot keep a retired visit alive.
        entry.visit_id == Some(self.visit_id)
            || self
                .fixed_owner
                .as_ref()
                .is_some_and(|(p, page)| p == path && page == &entry.page_id)
    }
}

impl CatalogVisitManager {
    fn collect_unreferenced(&mut self, mount: Option<u64>, pages: &WorkbenchPages) {
        for id in self.tab_order.clone() {
            if let Some(v) = self.visit(id)
                && v.mount == mount
                && !(v.fixed.is_some() && v.fixed_owner.is_none())
                && !pages.entries().any(|(path, e)| v.referenced_by(path, e))
            {
                self.close_visit(id);
            }
        }
    }

    /// Bound history by both page depth and the visit budget. Remove the
    /// oldest disposable history entries first, never a visible sibling.
    fn make_room(&mut self, mount: Option<u64>, pages: &mut WorkbenchPages) -> Option<()> {
        if self.tab_order.len() < MAX_CATALOG_VISITS_PER_WINDOW {
            return Some(());
        }
        let oldest = self.tab_order.iter().copied().find(|&id| {
            self.visit(id).is_some_and(|v| {
                v.mount == mount
                    && v.fixed.is_none()
                    && !pages
                        .current_entries()
                        .any(|(path, e)| v.referenced_by(path, e))
            })
        })?;
        pages.retain_visits(|id| id != oldest);
        self.collect_unreferenced(mount, pages);
        (self.tab_order.len() < MAX_CATALOG_VISITS_PER_WINDOW).then_some(())
    }

    fn focus_row(&mut self, visit: u64, key: &CatalogEntryKey) -> bool {
        if self.visit(visit).and_then(|v| v.entry_index(key)).is_none() {
            return false;
        }
        self.set_visit_focus(
            visit,
            Some(key.clone()),
            Some(key.clone()),
            Some(key.clone()),
        )
    }
}

impl PluginController {
    pub(in crate::plugins) fn close_provider_visits(&mut self, plugin: &str) {
        for id in self.catalog_visits.tab_order.clone() {
            if self
                .catalog_visits
                .visit(id)
                .is_some_and(|v| v.plugin_id == plugin)
            {
                self.catalog_visits.close_visit(id);
            }
        }
        self.close_retired_views();
    }

    pub(in crate::plugins) fn close_mounted_visits(&mut self, generation: u64) {
        for id in self.catalog_visits.tab_order.clone() {
            if self
                .catalog_visits
                .visit(id)
                .is_some_and(|v| v.mount == Some(generation))
            {
                self.catalog_visits.close_visit(id);
            }
        }
        self.close_retired_views();
    }

    // Host grants and installation identity govern wake-up. Live source
    // and request ownership are checked again at issue and receipt.
    pub(super) fn catalog_provider(&self, plugin: &str) -> Option<(&str, [u8; 32])> {
        let info = self.list().iter().find(|info| info.id == plugin)?;
        if self.safe_mode
            || !info.has_capability(Capability::MediaSource)
            || !matches!(
                info.status,
                PluginStatus::Dormant | PluginStatus::Loading | PluginStatus::Ready
            )
        {
            return None;
        }
        self.plugin_identity(plugin)
    }

    pub fn live_catalog_visit(&self, id: u64) -> Option<&CatalogVisit> {
        let v = self.catalog_visits.visit(id)?;
        let (installation, digest) = self.catalog_provider(&v.plugin_id)?;
        (v.provider_installation_id == installation && v.provider_digest == Some(digest))
            .then_some(v)
    }

    pub(crate) fn navigate_workbench(
        &mut self,
        wb: &mut ActiveCustomWorkbench,
        target: WorkbenchPageTarget<'_>,
        action: WorkbenchNavigation<'_>,
        now: Instant,
    ) -> Option<WorkbenchNavigationOutcome> {
        use WorkbenchNavigation as Nav;
        if wb.workbench_instance_id != target.instance
            || !self.alive_workbench_ids.contains(&target.instance)
            || self.plugin_identity(&wb.plugin_id)
                != Some((wb.installation_id.as_str(), wb.content_digest))
        {
            return None;
        }
        let (mount, pages) = match target.mount {
            Some(slot) if wb.pages.is_visible(slot.host_path) => {
                (Some(slot.generation), slot.pages)
            }
            Some(_) => return None,
            None => (None, &mut wb.pages),
        };
        let path = target.path;
        let current = if let Some(path) = path {
            if !pages.is_visible(path) {
                return None;
            }
            let entry = pages.get(path)?.current()?;
            if target.page.is_some_and(|page| entry.page_id != page) {
                return None;
            }
            Some(entry.clone())
        } else {
            None
        };
        let page = current.as_ref().map(|e| e.page_id.as_str());
        let bound = current.as_ref().and_then(|e| e.visit_id);
        let origin = |id| {
            self.live_catalog_visit(id).filter(|v| {
                v.mount == mount
                    && (Some(id) == bound || (v.fixed.is_some() && v.owned_by(mount, path, page)))
            })
        };
        let mut out = WorkbenchNavigationOutcome::default();
        let mut open = None;
        let mut folder = None;
        let mut focus = None;
        let mut visit = bound;
        let mut selected = current
            .as_ref()
            .and_then(|entry| entry.selected_entry.clone());
        let destination = match action {
            Nav::Fixed { plugin, source } => {
                if (mount.is_none() && plugin != wb.plugin_id)
                    || self
                        .catalog_visits
                        .fixed_visit(plugin, source, mount, path, page)
                        .is_some()
                {
                    return None;
                }
                let spec = NewCatalogVisit {
                    plugin_id: plugin.to_owned(),
                    provider_installation_id: self.catalog_provider(plugin)?.0.to_owned(),
                    source_id: source.source_id.clone(),
                    folder_id: source.folder_id.clone(),
                    tab_label: source.source_id.clone(),
                    ..Default::default()
                };
                self.catalog_visits.make_room(mount, pages)?;
                let id = self.catalog_visits.open_fixed(spec, source.clone());
                let v = self.catalog_visits.visit_mut(id)?;
                v.mount = mount;
                v.fixed_owner = path.zip(page).map(|(p, id)| (p.to_owned(), id.to_owned()));
                out.plugins = self.browse_visit(id, None, now);
                return Some(out);
            }
            Nav::Episode {
                visit,
                generation,
                segment,
                jump,
            } => {
                let v = origin(visit)?;
                if v.page_generation != generation || bound != Some(visit) {
                    return None;
                }
                let v = self.catalog_visits.visit_mut(visit)?;
                v.episode_segment = segment;
                v.jump = jump;
                return Some(out);
            }
            Nav::Retry { visit, generation }
            | Nav::More {
                visit, generation, ..
            } => {
                let v = origin(visit)?;
                if v.page_generation != generation || v.loading() {
                    return None;
                }
                let cursor = if let Nav::More { cursor, .. } = action {
                    (v.next_cursor() == Some(cursor)).then_some(())?;
                    Some(cursor.to_owned())
                } else {
                    v.error()?;
                    out.focus = v.focus_entry_id.clone().map(|key| (visit, key));
                    self.catalog_visits.retry_visit(visit);
                    None
                };
                out.plugins = self.browse_visit(visit, cursor, now);
                return Some(out);
            }
            Nav::RevealViewport => {
                pages.hidden_viewport()?;
                pages.reveal_viewport();
                self.catalog_visits.collect_unreferenced(mount, pages);
                self.close_retired_views();
                out.page_changed = true;
                return Some(out);
            }
            Nav::Back | Nav::Forward => {
                pages.retain_visits(|id| self.live_catalog_visit(id).is_some());
                let state = pages.get_mut(path?)?;
                let restored = if matches!(action, Nav::Back) {
                    state.navigate_back()?
                } else {
                    state.navigate_forward()?
                };
                out.focus = restored.focus.filter(|(id, key)| {
                    self.live_catalog_visit(*id).is_some_and(|v| {
                        v.mount == mount
                            && pages.current_entries().any(|(path, entry)| {
                                v.referenced_by(path, entry) && pages.is_visible(path)
                            })
                    }) && self.catalog_visits.focus_row(*id, key)
                });
                visit = restored.visit_id;
                if out.focus.is_none()
                    && let (Some(id), Some(key)) = (visit, restored.selected_entry)
                {
                    self.catalog_visits.focus_row(id, &key);
                }
                None
            }
            Nav::Page(dest) => Some(dest),
            Nav::Activate(id) => {
                let v = self.live_catalog_visit(id)?;
                if v.mount != mount || v.fixed.is_some() || Some(id) == bound {
                    return None;
                }
                visit = Some(id);
                selected = v
                    .folder
                    .as_ref()
                    .map(|row| row.key.clone())
                    .or_else(|| v.selected_entry_id.clone());
                out.focus = v.focus_entry_id.clone().map(|key| (id, key));
                Some(page?)
            }
            Nav::Browse {
                plugin,
                installation,
                source,
                fixed,
                destination,
            } => {
                let (owner, _) = self.catalog_provider(plugin)?;
                if owner != installation {
                    return None;
                }
                let (folder_id, tab_label) = if let Some(id) = fixed {
                    let v = origin(id)?;
                    if v.plugin_id != plugin || v.source_id != source {
                        return None;
                    }
                    (v.fixed.as_ref()?.folder_id.clone(), v.tab_label.clone())
                } else {
                    let name = self
                        .browsable_media_sources()
                        .into_iter()
                        .find(|s| s.plugin_id == plugin && s.id == source)?
                        .name;
                    (None, name.to_owned())
                };
                open = Some(NewCatalogVisit {
                    tab_label,
                    provider_installation_id: owner.to_owned(),
                    plugin_id: plugin.to_owned(),
                    source_id: source.to_owned(),
                    folder_id,
                    ..Default::default()
                });
                Some(destination)
            }
            Nav::OpenEntry { row, .. } | Nav::ShowEntry { row, .. } => {
                let v = origin(row.visit_id)?;
                if v.page_generation != row.page_generation
                    || v.replacing_entries()
                    || v.error().is_some()
                {
                    return None;
                }
                let item = v.find_entry(&row.key)?;
                visit = Some(v.visit_id);
                selected = Some(row.key.clone());
                if v.entry_index(&row.key).is_some() {
                    focus = Some(row);
                }
                match action {
                    Nav::ShowEntry { destination, .. } => Some(destination),
                    Nav::OpenEntry { destination, .. }
                        if item.entry.kind == SourceEntryKind::Folder =>
                    {
                        folder = Some(item.clone());
                        open = Some(NewCatalogVisit {
                            tab_label: item.entry.name.clone(),
                            provider_installation_id: v.provider_installation_id.clone(),
                            plugin_id: v.plugin_id.clone(),
                            source_id: v.source_id.clone(),
                            folder_id: Some(item.entry.id.clone()),
                            ..Default::default()
                        });
                        Some(destination.or(page)?)
                    }
                    Nav::OpenEntry { destination, .. } => Some(destination.unwrap_or("detail")),
                    _ => unreachable!(),
                }
            }
            Nav::Search {
                visit: id,
                query,
                destination,
            } => {
                let v = origin(id)?;
                let query = query.trim();
                if query.len() > 4096
                    || !self.window.media_sources().iter().any(|(p, _, s)| {
                        *p == v.plugin_id && s.id == v.source_id && s.supports_search
                    })
                {
                    return None;
                }
                let mut spec = v.request();
                spec.query = (!query.is_empty()).then(|| query.to_owned());
                open = Some(spec);
                Some(destination)
            }
            Nav::Filter {
                origin: painted,
                field,
                value,
            } => {
                let v = origin(bound?)?;
                open = Some(v.filter_request(painted, field, value)?);
                folder = v.folder.clone();
                None
            }
            Nav::Sibling {
                visit: id,
                generation,
                index,
            } => {
                let v = origin(id)?;
                if v.page_generation != generation || bound != Some(id) {
                    return None;
                }
                let entry = v.siblings.get(index)?.clone();
                let mut spec = v.request();
                spec.folder_id = Some(entry.id.clone());
                spec.tab_label.clone_from(&entry.name);
                spec.query = None;
                spec.filter.clear();
                let key =
                    CatalogEntryKey::new(&v.provider_installation_id, &v.source_id, &entry.id);
                folder = Some(CatalogVisitEntry { key, entry });
                open = Some(spec);
                None
            }
        };

        // Resolve first. A vanished page cannot create a tab, discard forward
        // history, retire a source view, or start a guest request.
        // The container that pushes the history entry must also remember
        // its originating row, even when the button is in a nested Pages.
        let scope = match destination {
            Some(dest) => pages.destination(path?, dest)?,
            None => path?,
        };
        let browse = if let Some(spec) = open {
            self.catalog_visits.make_room(mount, pages)?;
            let id = if let Some(old) = bound {
                self.catalog_visits.open_refinement(old, spec)
            } else {
                self.catalog_visits.open_visit(spec)
            };
            selected = folder.as_ref().map(|row| row.key.clone());
            let v = self.catalog_visits.visit_mut(id)?;
            v.mount = mount;
            v.folder = folder;
            visit = Some(id);
            Some(id)
        } else {
            None
        };
        let state = pages.get_mut(scope)?;
        if let Some(row) = focus {
            state.remember_row(row.visit_id, row.key.clone());
            self.catalog_visits.focus_row(row.visit_id, &row.key);
        }
        if let Some(dest) = destination {
            state.navigate_to(dest, visit, selected);
        } else if let Some(id) = browse {
            state.replace_visit(id, selected);
        }
        self.catalog_visits.active_visit_id = visit;
        self.catalog_visits.collect_unreferenced(mount, pages);
        self.close_retired_views();
        if let Some(id) = browse {
            out.plugins = self.browse_visit(id, None, now);
        }
        out.page_changed = true;
        Some(out)
    }
}
