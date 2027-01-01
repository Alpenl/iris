//! Only an independently checked package can supply an installed declaration.
//! The profile writer opens its store. ZIP inspection runs on a background worker.
mod bundled;

use super::{Grant, Item, PermList, PluginCenter, Status, Tag, TagList, Target};
use crate::ui::workspaces::Surface;
use gpui::SharedString;
use iris_base::rt::CancelToken;
use iris_plugin_host::{
    ProfileMode,
    catalog::{Catalog, Kind, LocalTrust},
    install::{InstallError, InstallStore, InstalledDeclaration, ReleaseVerifier, SelectedRelease},
    manifest::Registration,
};
use std::{borrow::Cow, collections::BTreeMap, io::ErrorKind, path::Path};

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
    verified_detail: SharedString,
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

#[inline]
pub(super) fn lower_key(id: &str) -> Cow<'_, str> {
    if id.bytes().any(|b| b.is_ascii_uppercase()) {
        Cow::Owned(id.to_ascii_lowercase())
    } else {
        Cow::Borrowed(id)
    }
}

fn approved(trust: &LocalTrust, selected: &SelectedRelease) -> bool {
    !selected.suspended()
        && trust
            .verify(selected.id(), selected.version())
            .is_ok_and(|r| r.sha256 == selected.sha256() && &r.source == selected.source())
}

fn format_verified_detail(selection: &SelectedRelease) -> SharedString {
    use std::fmt::Write;
    let mut label = version_label(selection.version(), selection.pinned());
    label.push_str(" · SHA-256");
    for group in selection.sha256().as_chunks::<8>().0 {
        label.push(' ');
        for byte in group {
            let _ = write!(label, "{byte:02x}");
        }
    }
    label.into()
}

impl ScanRequest {
    pub(in crate::ui::plugins) fn missing_scan(&self) -> Option<Scan> {
        self.store.is_none().then(|| Scan {
            scope: Some(self.scope),
            ..Scan::default()
        })
    }

    pub(in crate::ui::plugins) fn open(mut self, root: &Path) -> Result<Self, InstallError> {
        let root = root.join("plugins");
        if self.store.as_ref().is_some_and(|s| !s.belongs_to(&root)) {
            return Err(InstallError::Stale);
        }
        self.store = match InstallStore::open(&root, ProfileMode::Normal) {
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
        self.trust.restore_revocations(store)?;
        for record in store.selections()? {
            if cancel.is_cancelled() {
                return Err(InstallError::Stale);
            }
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
                .filter(|pkg| pkg.matches_selection(&record))
                .map(|pkg| pkg.into_declaration());
            scan.records.push((record, checked));
        }
        Ok(scan)
    }
}

fn version_label(version: &str, pinned: bool) -> String {
    let mut label = if crate::ui::plugins::short_release(version) {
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

    #[inline]
    fn record_for(&self, owner: &Registration) -> Option<&Record> {
        self.records
            .get(lower_key(owner.id()).as_ref())
            .filter(|row| row.owner.as_ref() == Some(owner))
    }

    pub(super) fn retire_untrusted(
        &mut self,
        index: &mut super::ManifestIndex,
        sessions: &mut Vec<super::Session>,
    ) -> Vec<Registration> {
        let stale: Vec<_> = self
            .records
            .values()
            .filter_map(|r| r.owner.as_ref())
            .filter(|owner| !self.authorized(owner))
            .cloned()
            .collect();
        for owner in &stale {
            retire(index, sessions, owner);
            if let Some(r) = self.records.get_mut(lower_key(owner.id()).as_ref()) {
                r.owner = None;
                r.surface = None;
            }
        }
        stale
    }

    pub(super) fn scope(&self) -> Option<(u64, u64)> {
        self.scope
    }

    #[inline]
    pub(super) fn owner_state(&self, owner: &Registration) -> (bool, bool, Option<SharedString>) {
        match self.record_for(owner) {
            Some(row) => (
                approved(&self.trust, &row.selection),
                true,
                Some(row.verified_detail.clone()),
            ),
            None => (true, false, None),
        }
    }

    pub(super) fn trust_signature(&self) -> u64 {
        let mut h = 0xcbf2_9ce4_8422_2325_u64;
        for (key, row) in &self.records {
            for &b in key.as_bytes() {
                h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
            }
            let revoked = matches!(
                self.trust
                    .verify(row.selection.id(), row.selection.version()),
                Err(InstallError::Revoked)
            );
            let flags = u64::from(approved(&self.trust, &row.selection))
                | (u64::from(revoked) << 1)
                | (u64::from(row.selection.suspended()) << 2)
                | (u64::from(row.selection.pinned()) << 3);
            h = (h ^ flags).wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    pub(super) fn registered(&self, owner: &Registration) -> bool {
        self.record_for(owner).is_some()
    }

    pub(super) fn authorized(&self, owner: &Registration) -> bool {
        self.record_for(owner)
            .is_none_or(|row| approved(&self.trust, &row.selection))
    }

    pub(super) fn surface(&self, owner: &Registration) -> Option<&Surface> {
        self.record_for(owner).and_then(|r| r.surface.as_ref())
    }

    pub(super) fn unverified_item(&self, plugin_id: &str) -> Option<Item> {
        let r = self.records.get(lower_key(plugin_id).as_ref())?;
        (r.selection.id() == plugin_id && r.owner.as_ref().is_none_or(|o| !self.authorized(o)))
            .then(|| self.build_unverified_item(r))
    }

    fn build_unverified_item(&self, record: &Record) -> Item {
        let selected = &record.selection;
        let mut label = version_label(selected.version(), selected.pinned());
        if selected.suspended() {
            label.push_str(" · 已停用");
        }
        if matches!(
            self.trust.verify(selected.id(), selected.version()),
            Err(InstallError::Revoked)
        ) {
            label.push_str(" · 此版本已撤销");
        }
        Item {
            configurable: false,
            owner: Target::Selection(selected.id().to_owned().into()),
            detail: Some(label.into()),
            tags: TagList::default(),
            status: Status::Unverified,
            permissions: PermList::default(),
        }
    }

    pub(super) fn unverified(&self) -> impl Iterator<Item = Item> + '_ {
        self.records
            .values()
            .filter(|r| r.owner.as_ref().is_none_or(|o| !self.authorized(o)))
            .map(|r| self.build_unverified_item(r))
    }
}

impl PluginCenter {
    pub(in crate::ui::plugins) fn installer(
        &self,
        scope: (u64, u64),
        snapshot: &super::Snapshot,
    ) -> Option<(Option<InstallStore>, LocalTrust)> {
        (!self.is_example_center()
            && snapshot.directory.is_none()
            && self.matches_profile(Some(scope))
            && self.current(ProfileMode::Normal, snapshot))
        .then(|| (self.installed.store.clone(), self.installed.trust.clone()))
    }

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
            .get(lower_key(target.id()).as_ref())?;
        let matches = match target {
            Target::Live(owner) => record.owner.as_ref() == Some(owner),
            Target::Selection(id) => {
                record.selection.id() == id.as_ref()
                    && record
                        .owner
                        .as_ref()
                        .is_none_or(|o| !self.installed.authorized(o))
            }
            Target::Listing(_) => false,
        };
        matches.then(|| record.selection.clone())
    }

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
            .get_mut(lower_key(selected.id()).as_ref())
            .filter(|row| row.selection.same_selection(selected))
        else {
            return false;
        };
        if revoke {
            self.installed
                .trust
                .revoke_version(selected.id(), selected.version());
        }
        record.surface = None;
        if let Some(owner) = record.owner.take() {
            retire(&mut self.index, &mut self.sessions, &owner);
            self.retire_owner_services(&owner);
        }
        self.revision = super::next_revision();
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
        self.edit(|_, _| ()).is_some()
    }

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
        let record = self.installed.record_for(owner)?;
        Some((
            self.installed.store.clone()?,
            record.selection.clone(),
            self.installed.trust.clone(),
        ))
    }

    pub(in crate::ui::plugins) fn scan_request(&self, scope: (u64, u64)) -> Option<ScanRequest> {
        (self.mode == ProfileMode::Normal
            && !self.is_example_center()
            && self.installed.scope.is_none_or(|old| old == scope))
        .then(|| ScanRequest {
            scope,
            store: self.installed.store.clone(),
            trust: self.installed.trust.clone(),
        })
    }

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
            let declaration =
                checked.filter(|d| d.matches_selection(&selection) && d.verify(trust).is_ok());
            if let Some(old) = prior.as_ref().filter(|old| {
                old.selection.same_selection(&selection)
                    && old.owner.is_some() == declaration.is_some()
                    && old
                        .owner
                        .as_ref()
                        .is_none_or(|o| self.index.get(o).is_some())
            }) {
                let _ = old;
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
                .and_then(|d| d.register(&mut self.index, trust).ok());
            let surface = owner
                .as_ref()
                .and(declaration.as_ref())
                .and_then(|d| d.workspace_view())
                .and_then(Surface::read);
            let verified_detail = format_verified_detail(&selection);
            next.insert(
                id,
                Record {
                    selection,
                    owner,
                    surface,
                    verified_detail,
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
            self.revision = super::next_revision();
        }
        changed
    }
}

fn retire(
    index: &mut super::ManifestIndex,
    sessions: &mut Vec<super::Session>,
    owner: &Registration,
) {
    sessions.retain(|s| !s.registered_for(owner));
    index.remove(owner);
}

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
            owner: Target::Listing(entry.id.clone().into()),
            detail: Some(format!("接口 {}", entry.api_version).into()),
            tags: TagList::single(match entry.kind {
                Kind::Theme => Tag::Theme,
                Kind::Source => Tag::Source,
                Kind::Tool => Tag::Tool,
            }),
            status: if entry.compatibility(env!("CARGO_PKG_VERSION")).is_ok() {
                Status::Compatible
            } else {
                Status::Incompatible
            },
            permissions: PermList::from_iter(
                entry.permissions_hint.iter().map(|&cap| (cap, Grant::Hint)),
            ),
        })
        .collect())
}

#[cfg(test)]
mod tests;
