//! Only an independently checked package can supply an installed declaration.
//! The profile writer opens its store. ZIP inspection runs on a background worker.
mod bundled;

use super::{Grant, Item, PluginCenter, Status, Tag, Target};
use crate::ui::workspaces::Surface;
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    ProfileMode,
    catalog::{Catalog, Kind, LocalTrust},
    install::{InstallError, InstallStore, InstalledDeclaration, ReleaseVerifier, SelectedRelease},
    manifest::Registration,
};
use std::{collections::BTreeMap, io::ErrorKind, path::Path, rc::Rc};

#[derive(Default)]
pub(super) struct Inventory {
    scope: Option<(u64, u64)>,
    store: Option<InstallStore>,
    trust: LocalTrust,
    records: BTreeMap<String, Record>,
}

struct Record {
    selection: SelectedRelease,
    owner: Option<Registration>,
    surface: Option<Surface>,
}

pub(in crate::ui::plugins) struct ScanRequest {
    scope: (u64, u64),
    store: Option<InstallStore>,
    trust: LocalTrust,
}

#[derive(Default)]
pub(in crate::ui::plugins) struct Scan {
    scope: Option<(u64, u64)>,
    store: Option<InstallStore>,
    records: Vec<(SelectedRelease, Option<InstalledDeclaration>)>,
    #[cfg(test)]
    pub(in crate::ui::plugins) reopens: usize,
}

fn approved(trust: &LocalTrust, selected: &SelectedRelease) -> bool {
    trust
        .verify(selected.id(), selected.version())
        .is_ok_and(|release| {
            release.sha256 == selected.sha256() && &release.source == selected.source()
        })
}

impl ScanRequest {
    pub(in crate::ui::plugins) fn missing_scan(&self) -> Option<Scan> {
        self.store.is_none().then(|| Scan {
            scope: Some(self.scope),
            ..Scan::default()
        })
    }

    /// This runs on the profile writer. Never create a directory on open or
    /// convey the profile path to the view. Reuse the store's owner each time.
    pub(in crate::ui::plugins) fn open(mut self, root: &Path) -> Result<Self, InstallError> {
        let root = root.join("plugins");
        if self
            .store
            .as_ref()
            .is_some_and(|store| !store.belongs_to(&root))
        {
            return Err(InstallError::Stale);
        }
        let store = InstallStore::open(&root, ProfileMode::Normal);
        self.store = match store {
            Ok(fresh) => Some(self.store.unwrap_or(fresh)),
            Err(InstallError::Io(ErrorKind::NotFound)) => None,
            Err(error) => return Err(error),
        };
        Ok(self)
    }

    pub(in crate::ui::plugins) fn read(self, cancel: &CancelToken) -> Result<Scan, InstallError> {
        if cancel.is_cancelled() {
            return Err(InstallError::Stale);
        }
        let mut scan = Scan {
            scope: Some(self.scope),
            store: self.store,
            ..Scan::default()
        };
        let Some(store) = &scan.store else {
            return Ok(scan);
        };
        // A selection or restored approval must never supersede a local block.
        self.trust.restore_revocations(store)?;
        for record in store.selections()? {
            if cancel.is_cancelled() {
                return Err(InstallError::Stale);
            }
            // selections() already read each record. Only a matching local
            // decision warrants a fresh record, stamp and archive check.
            if !approved(&self.trust, &record) {
                scan.records.push((record, None));
                continue;
            }
            #[cfg(test)]
            {
                scan.reopens += 1;
            }
            let checked = store
                .current(record.id(), &self.trust)
                .ok()
                .flatten()
                .filter(|package| package.matches_selection(&record))
                .map(|package| package.into_declaration());
            scan.records.push((record, checked));
        }
        Ok(scan)
    }
}

fn version_label(version: &str, pinned: bool) -> String {
    // Version is free-form in the manifest. Permit a short numeric release
    // here, never relay raw build strings, source locations or author data.
    let parts: Vec<_> = version.split('.').collect();
    let mut label = if parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 8 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        format!("版本 {version}")
    } else {
        "本机选择记录".to_owned()
    };
    if pinned {
        label.push_str(" · 已固定");
    }
    label
}

impl Inventory {
    pub(super) fn new(trust: LocalTrust) -> Self {
        Self {
            trust,
            ..Self::default()
        }
    }

    pub(super) fn retire_untrusted(
        &mut self,
        index: &mut super::ManifestIndex,
        sessions: &mut Vec<super::Session>,
    ) -> Vec<Registration> {
        let stale: Vec<_> = self
            .records
            .values()
            .filter_map(|record| record.owner.as_ref())
            .filter(|owner| !self.authorized(owner))
            .cloned()
            .collect();
        for owner in &stale {
            retire(index, sessions, owner);
            if let Some(record) = self.records.get_mut(&owner.id().to_ascii_lowercase()) {
                record.owner = None;
                record.surface = None;
            }
        }
        stale
    }

    pub(super) fn scope(&self) -> Option<(u64, u64)> {
        self.scope
    }

    pub(super) fn registered(&self, owner: &Registration) -> bool {
        self.records
            .get(&owner.id().to_ascii_lowercase())
            .is_some_and(|row| row.owner.as_ref() == Some(owner))
    }

    pub(super) fn authorized(&self, owner: &Registration) -> bool {
        self.records
            .get(&owner.id().to_ascii_lowercase())
            .filter(|row| row.owner.as_ref() == Some(owner))
            .is_none_or(|row| approved(&self.trust, &row.selection))
    }

    pub(super) fn surface(&self, owner: &Registration) -> Option<&Surface> {
        self.records
            .get(&owner.id().to_ascii_lowercase())
            .filter(|record| record.owner.as_ref() == Some(owner))
            .and_then(|record| record.surface.as_ref())
    }

    pub(super) fn detail(&self, owner: &Registration) -> Option<String> {
        let record = self.records.get(&owner.id().to_ascii_lowercase())?;
        if record.owner.as_ref() != Some(owner) {
            return None;
        }
        // Group the digest to allow wrapping inside narrow confirmation pages.
        use std::fmt::Write;
        let mut label = version_label(record.selection.version(), record.selection.pinned());
        label.push_str(" · SHA-256");
        for group in record.selection.sha256().as_chunks::<8>().0 {
            label.push(' ');
            for byte in group {
                write!(label, "{byte:02x}").ok()?;
            }
        }
        Some(label)
    }

    pub(super) fn unverified(&self) -> impl Iterator<Item = Item> {
        self.records
            .values()
            .filter(|record| {
                record
                    .owner
                    .as_ref()
                    .is_none_or(|owner| !self.authorized(owner))
            })
            .map(|record| Item {
                configurable: false,
                owner: Target::Selection(record.selection.id().to_owned()),
                detail: Some({
                    let selected = &record.selection;
                    let mut label = version_label(selected.version(), selected.pinned());
                    if matches!(
                        self.trust.verify(selected.id(), selected.version()),
                        Err(InstallError::Revoked)
                    ) {
                        label.push_str(" · 此版本已撤销");
                    }
                    label
                }),
                tags: vec![],
                status: Status::Unverified,
                permissions: vec![],
            })
    }
}

impl PluginCenter {
    pub(in crate::ui::plugins) fn installer(
        &self,
        scope: (u64, u64),
        snapshot: &super::Snapshot,
    ) -> Option<(Option<InstallStore>, LocalTrust)> {
        if self.is_example_center()
            || snapshot.directory.is_some()
            || !self.matches_profile(Some(scope))
            || !self.current(ProfileMode::Normal, snapshot)
        {
            return None;
        }
        Some((self.installed.store.clone(), self.installed.trust.clone()))
    }

    /// Records remain removable even when an archive has disappeared or lost
    /// approval. A discovery row can never stand in for the installed selection.
    pub(in crate::ui::plugins) fn selected_release(
        &self,
        scope: (u64, u64),
        snapshot: &super::Snapshot,
    ) -> Option<SelectedRelease> {
        self.installer(scope, snapshot)?;
        let target = &snapshot.current()?.owner;
        let record = self
            .installed
            .records
            .get(&target.id().to_ascii_lowercase())?;
        let matches = match target {
            Target::Live(owner) => record.owner.as_ref() == Some(owner),
            Target::Selection(id) => {
                record.selection.id() == id
                    && record
                        .owner
                        .as_ref()
                        .is_none_or(|owner| !self.installed.authorized(owner))
            }
            Target::Listing(_) => false,
        };
        matches.then(|| record.selection.clone())
    }

    /// Stop the exact previous instance before queuing a confirmed replacement,
    /// removal or block. A failed write can never resume sessions or grants.
    pub(in crate::ui::plugins) fn retire_selection(
        &mut self,
        scope: (u64, u64),
        snapshot: &super::Snapshot,
        selected: &SelectedRelease,
        revoke: bool,
    ) -> bool {
        if self.installer(scope, snapshot).is_none() {
            return false;
        }
        let Some(record) = self
            .installed
            .records
            .get_mut(&selected.id().to_ascii_lowercase())
            .filter(|row| row.selection.same_selection(selected))
        else {
            return false;
        };
        if revoke {
            self.installed
                .trust
                .revoke_version(selected.id(), selected.version());
        }
        let retired_owner = record.owner.take();
        record.surface = None;
        if let Some(owner) = retired_owner {
            retire(&mut self.index, &mut self.sessions, &owner);
            self.retire_owner_services(&owner);
        }
        self.revision = Rc::new(());
        true
    }

    #[cfg(feature = "devtools")]
    pub(in crate::ui::plugins) fn revoke_fixture(
        &mut self,
        scope: (u64, u64),
        snapshot: &super::Snapshot,
    ) -> bool {
        if self.installer(scope, snapshot).is_none() {
            return false;
        }
        let Some((_, selected, trust)) = snapshot
            .current()
            .and_then(|item| item.owner.registration())
            .and_then(|owner| self.installation(scope, owner))
        else {
            return false;
        };
        trust.revoke_version(selected.id(), selected.version());
        // Invalidate all windows and cancel affected workers before returning.
        // The selection, retained bytes and any user work stay on disk.
        self.edit(|_, _| ()).is_some()
    }

    /// A background runner must re-open the selected release, compare its
    /// record stamp and recheck authorization before invoking any command.
    pub(in crate::ui) fn installation(
        &self,
        scope: (u64, u64),
        owner: &Registration,
    ) -> Option<(InstallStore, SelectedRelease, LocalTrust)> {
        if self.mode != ProfileMode::Normal
            || self.is_example_center()
            || self.installed.scope() != Some(scope)
            || self.index.get(owner)?.entry.is_none()
            || !self.installed.authorized(owner)
        {
            return None;
        }
        let record = self
            .installed
            .records
            .get(&owner.id().to_ascii_lowercase())?;
        if record.owner.as_ref() != Some(owner) {
            return None;
        }
        Some((
            self.installed.store.clone()?,
            record.selection.clone(),
            self.installed.trust.clone(),
        ))
    }

    pub(in crate::ui::plugins) fn scan_request(&self, scope: (u64, u64)) -> Option<ScanRequest> {
        if self.mode != ProfileMode::Normal
            || self.is_example_center()
            || self.installed.scope.is_some_and(|old| old != scope)
        {
            return None;
        }
        Some(ScanRequest {
            scope,
            store: self.installed.store.clone(),
            trust: self.installed.trust.clone(),
        })
    }

    /// A delayed scan must be rejected by the calling panel before reaching
    /// here. Unchanged, still-verified selections retain their registration.
    pub(in crate::ui::plugins) fn reconcile(&mut self, scan: Scan) -> bool {
        if self.mode != ProfileMode::Normal || self.is_example_center() {
            return false;
        }
        if let Some(scope) = scan.scope {
            if self.installed.scope.is_some_and(|old| old != scope) {
                return false;
            }
            self.installed.scope = Some(scope);
        }
        let trust = &self.installed.trust;
        let mut next = BTreeMap::new();
        let mut changed = false;
        let mut retired_owners = Vec::new();
        for (selection, checked) in scan.records {
            let id = selection.id().to_ascii_lowercase();
            let prior = self.installed.records.remove(&id);
            let declaration = checked
                .filter(|item| item.matches_selection(&selection) && item.verify(trust).is_ok());
            let retained = prior.as_ref().is_some_and(|old| {
                old.selection.same_selection(&selection)
                    && old.owner.is_some() == declaration.is_some()
                    && old
                        .owner
                        .as_ref()
                        .is_none_or(|owner| self.index.get(owner).is_some())
            });
            if retained {
                if let Some(record) = prior {
                    next.insert(id, record);
                }
                continue;
            }
            changed = true;
            if let Some(owner) = prior.and_then(|old| old.owner) {
                retire(&mut self.index, &mut self.sessions, &owner);
                retired_owners.push(owner);
            }
            let owner = declaration
                .as_ref()
                .and_then(|item| item.register(&mut self.index, trust).ok());
            let surface = owner
                .as_ref()
                .and(declaration.as_ref())
                .and_then(|item| item.workspace_view())
                .and_then(Surface::read);
            next.insert(
                id,
                Record {
                    selection,
                    owner,
                    surface,
                },
            );
        }
        changed |= !self.installed.records.is_empty();
        for old in self.installed.records.values() {
            if let Some(owner) = &old.owner {
                retire(&mut self.index, &mut self.sessions, owner);
                retired_owners.push(owner.clone());
            }
        }
        self.installed.records = next;
        self.installed.store = scan.store;
        for owner in &retired_owners {
            self.retire_owner_services(owner);
        }
        if changed {
            self.revision = Rc::new(());
        }
        changed
    }
}

fn retire(
    index: &mut super::ManifestIndex,
    sessions: &mut Vec<super::Session>,
    owner: &Registration,
) {
    // Drop cancels workers and clears grants. A disabled session can no
    // longer be released by its retired activation ID, so remove it too.
    sessions.retain(|session| !session.registered_for(owner));
    index.remove(owner);
}

/// Sanitize discovery before returning to GPUI. No directory entry creates a
/// Registration or contributes a command, even when its ID is already installed.
pub(in crate::ui::plugins) fn discover(
    path: &Path,
    mode: ProfileMode,
) -> Result<Vec<Item>, &'static str> {
    let catalog =
        Catalog::read(path, mode).map_err(|_| "无法读取目录，请检查本地 registry.json。")?;
    Ok(catalog
        .entries()
        .iter()
        .map(|entry| Item {
            configurable: false,
            owner: Target::Listing(entry.id.clone()),
            detail: Some(format!("接口 {}", entry.api_version)),
            tags: vec![match entry.kind {
                Kind::Theme => Tag::Theme,
                Kind::Source => Tag::Source,
                Kind::Tool => Tag::Tool,
            }],
            status: if entry.compatibility(env!("CARGO_PKG_VERSION")).is_ok() {
                Status::Compatible
            } else {
                Status::Incompatible
            },
            permissions: entry
                .permissions_hint
                .iter()
                .map(|&cap| (cap, Grant::Hint))
                .collect(),
        })
        .collect())
}

#[cfg(test)]
mod tests;
