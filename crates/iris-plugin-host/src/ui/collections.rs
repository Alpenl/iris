//! One bounded, window-local collection per mounted sidebar or dock panel. The
//! widget tree carries the declaration only. Incremental replies never replace
//! that tree.

use super::{Binding, DirtySlots, WindowSession, slots::Slots};
use crate::{
    hub::EventOrigin,
    instance::next_id,
    ledger::{Ledger, Reservation, Resource},
};
use iris_api::{
    SidebarPanel, Widget,
    content::{
        CollectionBatch, CollectionChange, CollectionRead, CollectionReason, CollectionRow,
        ContentScope,
    },
    v2::{Capability, ErrorCode, Generation, HostCommand, HostEvent, Id, MESSAGE_LIMIT, WireU64},
};
use iris_base::net::http_client::HttpCancel;
use std::{
    cell::RefCell,
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

const READ_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ROWS: usize = 256;
const MAX_RESIDENT_BYTES: usize = 8 << 20;

struct Resident {
    row: CollectionRow,
    bytes: usize,
    _lease: Reservation,
}

#[derive(Clone, Default)]
struct Range {
    rows: Arc<[Arc<Resident>]>,
    revision: WireU64,
    before: bool,
    after: bool,
}

impl Range {
    fn edge(&self, reason: CollectionReason) -> Option<&str> {
        match reason {
            CollectionReason::Before => self.rows.first(),
            CollectionReason::After => self.rows.last(),
            _ => None,
        }
        .map(|r| r.row.key.as_str())
    }

    /// All edits are evaluated against a temporary sequence of shared rows.
    /// An invalid last operation or failed reservation drops only new leases.
    fn stage(
        &self,
        batch: &CollectionBatch,
        pending: &Pending,
        ledger: &Ledger,
        owner: &str,
    ) -> Result<Self, ErrorCode> {
        if self.revision != batch.base_revision {
            return Err(ErrorCode::StaleHandle);
        }
        let mut rows = self.rows.to_vec();
        let reserve = |row: &CollectionRow| -> Result<Arc<Resident>, ErrorCode> {
            if let Some(old) = self.rows.iter().find(|r| r.row.key == row.key) {
                if old.row == *row {
                    return Ok(old.clone());
                }
                if row.revision <= old.row.revision {
                    return Err(ErrorCode::InvalidArgument);
                }
            }
            // Bound both the compact representation and the expanded widget
            // tree. Keep no reference to the actor reply or unrelated blobs.
            let bytes = crate::json_len(row, MESSAGE_LIMIT)? * 16 + 256;
            let lease = ledger.reserve(owner, &[(Resource::HostBytes, bytes as u64)])?;
            Ok(Arc::new(Resident {
                row: row.clone(),
                bytes,
                _lease: lease,
            }))
        };
        for change in &batch.changes {
            let position = |key: &str| {
                rows.iter()
                    .position(|r| r.row.key == key)
                    .ok_or(ErrorCode::StaleHandle)
            };
            match change {
                CollectionChange::Reset { rows: next } => {
                    rows = next.iter().map(reserve).collect::<Result<_, _>>()?;
                }
                CollectionChange::Insert { after, rows: items } => {
                    let at = after
                        .as_deref()
                        .map(position)
                        .transpose()?
                        .map_or(0, |ix| ix + 1);
                    let inserted = items.iter().map(reserve).collect::<Result<Vec<_>, _>>()?;
                    rows.splice(at..at, inserted);
                }
                CollectionChange::Replace { row } => {
                    let ix = position(&row.key)?;
                    rows[ix] = reserve(row)?;
                }
                CollectionChange::Remove { key } => {
                    let ix = position(key)?;
                    rows.remove(ix);
                }
            }
        }
        let mut seen = HashSet::with_capacity(rows.len());
        if rows.iter().any(|r| !seen.insert(r.row.key.as_str())) {
            return Err(ErrorCode::InvalidArgument);
        }
        let changed =
            !batch.changes.is_empty() || self.before != batch.before || self.after != batch.after;
        if self.revision.0.checked_add(u64::from(changed)) != Some(batch.revision.0) {
            return Err(ErrorCode::StaleHandle);
        }
        let mut bytes = rows.iter().map(|row| row.bytes).sum::<usize>();
        let (mut first, mut end) = (0, rows.len());
        let anchor = pending
            .anchor
            .as_deref()
            .and_then(|k| rows.iter().position(|r| r.row.key == k));
        while end - first > MAX_ROWS || bytes > MAX_RESIDENT_BYTES {
            let trim_front = match pending.reason {
                CollectionReason::Before => false,
                CollectionReason::After => true,
                _ => anchor.is_some_and(|i| i - first > end - i - 1),
            };
            let ix = if trim_front { first } else { end - 1 };
            if anchor == Some(ix) || end - first <= 1 {
                return Err(ErrorCode::QuotaExceeded);
            }
            bytes -= rows[ix].bytes;
            if trim_front {
                first += 1;
            } else {
                end -= 1;
            }
        }
        Ok(Self {
            before: batch.before || first != 0,
            after: batch.after || end != rows.len(),
            revision: batch.revision,
            rows: rows[first..end].into(),
        })
    }
}

struct Pending {
    id: Id,
    reason: CollectionReason,
    anchor: Option<String>,
    deadline: Instant,
    cancel: HttpCancel,
}

#[derive(Default)]
struct Reads {
    started: bool,
    refresh: bool,
    restore: bool,
    pending: Option<Pending>,
    // The failed direction is retained for an explicit retry.
    failed: Option<(CollectionReason, bool)>,
}

impl Reads {
    fn needed(&self) -> Option<CollectionReason> {
        if self.pending.is_some() || self.failed.is_some() {
            None
        } else if self.restore {
            Some(CollectionReason::Restore)
        } else if !self.started {
            Some(CollectionReason::Initial)
        } else if self.refresh {
            Some(CollectionReason::Refresh)
        } else {
            None
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        if let Some(pending) = self.pending.take_if(|p| p.deadline <= now) {
            pending.cancel.cancel();
            self.failed = Some((pending.reason, true));
            return true;
        }
        false
    }

    fn complete(
        &mut self,
        current: &mut Range,
        batch: &CollectionBatch,
        ledger: &Ledger,
        owner: &str,
    ) -> bool {
        let Some(pending) = self.pending.take_if(|p| p.id == batch.request_id) else {
            return false;
        };
        let reason = pending.reason;
        match current.stage(batch, &pending, ledger, owner) {
            Ok(next) => {
                let more = match reason {
                    CollectionReason::Before => next.before,
                    CollectionReason::After => next.after,
                    _ => false,
                };
                if more && current.edge(reason) == next.edge(reason) {
                    // Avoid an automatic loop on an exhausted but incorrectly
                    // advertised edge. A manual retry may still make progress.
                    self.failed = Some((reason, true));
                }
                *current = next;
            }
            Err(ErrorCode::StaleHandle) if reason != CollectionReason::Restore => {
                self.restore = true;
            }
            Err(_) => self.failed = Some((reason, true)),
        }
        true
    }
}

pub(super) struct Mount {
    cancel: HttpCancel,
    binding: Arc<Binding>,
    ledger: Ledger,
    /// The dock panel showing the list, or `None` for the sidebar.
    panel: Option<Id>,
    context: Id,
    media: Option<Id>,
    position: (usize, usize),
    id: String,
    data_key: String,
    mount_id: Id,
    current: Range,
    reads: RefCell<Reads>,
}

impl Drop for Mount {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Mount {
    fn live(&self, binding: &Arc<Binding>, generation: Generation) -> bool {
        !self.cancel.is_cancelled()
            && Arc::ptr_eq(&self.binding, binding)
            && binding.is_live()
            && self.context == generation.context
            && self.media.is_none_or(|media| media == generation.media)
    }
}

/// A cheap read-only snapshot, kept alive only while drawing the visible list.
#[derive(Clone)]
pub struct CollectionView {
    pub mount_id: Id,
    pub revision: WireU64,
    pub before: bool,
    pub after: bool,
    pub needed: Option<CollectionReason>,
    pub pending: Option<(Id, Instant)>,
    /// Rows the reader is waiting for. A refresh of rows already on screen is
    /// not one of them, so it never adds a status line that shifts the list.
    pub loading: bool,
    pub failed: Option<(CollectionReason, bool)>,
    rows: Arc<[Arc<Resident>]>,
}

impl CollectionView {
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &CollectionRow> + DoubleEndedIterator {
        self.rows.iter().map(|row| &row.row)
    }

    pub fn row(&self, index: usize) -> Option<&CollectionRow> {
        self.rows.get(index).map(|row| &row.row)
    }
}

struct Declaration<'a> {
    position: (usize, usize),
    id: &'a str,
    data_key: &'a str,
    scope: ContentScope,
}

fn declared(si: usize, widgets: &[Widget]) -> Option<Declaration<'_>> {
    widgets.iter().enumerate().find_map(|(wi, widget)| {
        if let Widget::Collection {
            id,
            data_key,
            scope,
            ..
        } = widget
        {
            Some(Declaration {
                position: (si, wi),
                id,
                data_key,
                scope: *scope,
            })
        } else {
            None
        }
    })
}

fn declaration(panel: &SidebarPanel) -> Option<Declaration<'_>> {
    panel
        .sections
        .iter()
        .enumerate()
        .find_map(|(si, section)| declared(si, &section.widgets))
}

impl DirtySlots {
    fn mark(&mut self, panel: Option<Id>, changed: bool) {
        match panel {
            Some(_) => self.panels |= changed,
            None => self.sidebar |= changed,
        }
    }
}

impl Slots {
    /// Invalidate on *each* actual transition. In particular A -> B -> A
    /// within one poll cannot reuse the original A request. New mounts are
    /// still created only after every adopted projection has been applied.
    pub(super) fn adopt_sidebar(
        &mut self,
        panel: Option<&SidebarPanel>,
        generation: Generation,
    ) -> bool {
        let previous = self.sidebar_generation();
        let same_panel = self.sidebar() == panel;
        if same_panel
            && previous
                .is_none_or(|g| g.media == generation.media && g.context == generation.context)
        {
            return false;
        }
        let next = panel.and_then(declaration);
        let media_scoped = next
            .as_ref()
            .is_some_and(|d| d.scope == ContentScope::Media);
        if let Some(old) = previous {
            if old.context > generation.context || (media_scoped && old.media > generation.media) {
                return false;
            }
            if same_panel
                && (next.is_none() || (old.context == generation.context && !media_scoped))
            {
                return false;
            }
        }
        self.keep_collection(None, next.as_ref(), generation);
        true
    }

    pub(super) fn adopt_panel(&mut self, panel: Id, widgets: &[Widget], generation: Generation) {
        self.keep_collection(Some(panel), declared(0, widgets).as_ref(), generation);
    }

    fn keep_collection(
        &mut self,
        panel: Option<Id>,
        next: Option<&Declaration<'_>>,
        generation: Generation,
    ) {
        if self.collections.get(&panel).is_some_and(|m| {
            !m.live(&self.binding, generation)
                || next.is_none_or(|d| {
                    d.position != m.position
                        || d.id != m.id
                        || d.data_key != m.data_key
                        || (d.scope == ContentScope::Media) != m.media.is_some()
                })
        }) {
            self.collections.remove(&panel);
        }
    }

    pub(super) fn cancel_collection(&self, next: Option<Generation>) {
        for mount in self.collections.values() {
            if next.is_none_or(|g| !mount.live(&self.binding, g)) {
                mount.cancel.cancel();
            }
        }
    }

    pub(super) fn receive_collection(
        &mut self,
        generation: Generation,
        command: &HostCommand,
        dirty: &mut DirtySlots,
    ) -> bool {
        let mount_id = match command {
            HostCommand::CollectionBatch { batch } => batch.mount_id,
            HostCommand::CollectionError { mount_id, .. }
            | HostCommand::CollectionChanged { mount_id } => *mount_id,
            _ => return false,
        };
        let owner = &self.binding.installed;
        let Some(mount) = self
            .collections
            .values_mut()
            .find(|m| m.mount_id == mount_id && m.live(&self.binding, generation))
        else {
            return true;
        };
        let reads = mount.reads.get_mut();
        let expired = reads.expire(Instant::now());
        let changed = match command {
            HostCommand::CollectionBatch { batch } => reads.complete(
                &mut mount.current,
                batch,
                &mount.ledger,
                &owner.installation_id,
            ),
            HostCommand::CollectionError {
                request_id,
                retryable,
                ..
            } => {
                if let Some(pending) = reads.pending.take_if(|p| p.id == *request_id) {
                    reads.failed = Some((pending.reason, *retryable));
                    true
                } else {
                    false
                }
            }
            HostCommand::CollectionChanged { .. } => {
                let changed = !reads.refresh;
                reads.refresh = true;
                changed && reads.pending.is_none()
            }
            _ => unreachable!(),
        };
        dirty.mark(mount.panel, expired || changed);
        true
    }
}

impl WindowSession {
    /// Called after both the ordered inbox and coalesced component snapshots.
    /// Visibility-driven reads start later, never from an overwritten panel.
    pub(super) fn reconcile_collections(&mut self, dirty: &mut DirtySlots) {
        let generation = self.generation();
        let panels = &self.panels.get_mut().mounts;
        for slot in self.slots.values_mut() {
            slot.collections.retain(|panel, mount| {
                let live = mount.live(&slot.binding, generation)
                    && panel.is_none_or(|id| panels.contains_key(&id));
                let expired = mount.reads.get_mut().expire(Instant::now());
                dirty.mark(*panel, !live || expired);
                live
            });
            if !slot.binding.is_live() {
                continue;
            }
            let mut wanted = Vec::new();
            if dirty.sidebar
                && let Some(d) = slot.sidebar().and_then(declaration)
                && let Some(declared_in) = slot.sidebar_generation()
            {
                wanted.push((None, d, declared_in));
            }
            if dirty.panels {
                wanted.extend(panels.values().filter_map(|p| {
                    let declared_in = p.declared_in(&slot.binding)?;
                    Some((Some(p.mount_id), declared(0, &p.widgets)?, declared_in))
                }));
            }
            let mut mounts = Vec::new();
            for (panel, d, declared_in) in wanted {
                let media = (d.scope == ContentScope::Media).then_some(generation.media);
                if slot.collections.contains_key(&panel)
                    || declared_in.context != generation.context
                    || media.is_some_and(|m| m != declared_in.media)
                {
                    continue;
                }
                let (Some(ledger), Ok(mount_id)) = (self.client.ledger(), next_id()) else {
                    continue;
                };
                let cancel = HttpCancel::default();
                if slot.binding.link_request(&cancel).is_err() {
                    continue;
                }
                mounts.push((
                    panel,
                    Box::new(Mount {
                        cancel,
                        binding: slot.binding.clone(),
                        ledger,
                        panel,
                        context: generation.context,
                        media,
                        position: d.position,
                        id: d.id.to_owned(),
                        data_key: d.data_key.to_owned(),
                        mount_id: Id(mount_id),
                        current: Range::default(),
                        reads: RefCell::default(),
                    }),
                ));
            }
            slot.collections.extend(mounts);
        }
    }

    fn live_collection(&self, plugin_id: &str, test: impl Fn(&Mount) -> bool) -> Option<&Mount> {
        let binding = self.binding(plugin_id)?;
        let generation = self.generation();
        self.slots
            .get(plugin_id)?
            .collections
            .values()
            .map(Box::as_ref)
            .find(|m| test(m) && m.live(binding, generation))
            .filter(|_| self.enabled(plugin_id))
    }

    /// `panel` is the dock panel mount, or `None` for the sidebar.
    pub fn collection(
        &self,
        plugin_id: &str,
        panel: Option<Id>,
        id: &str,
    ) -> Option<CollectionView> {
        let mount = self.live_collection(plugin_id, |m| m.panel == panel && m.id == id)?;
        let mut reads = mount.reads.borrow_mut();
        reads.expire(Instant::now());
        let needed = reads.needed();
        let reason = reads.pending.as_ref().map(|p| p.reason).or(needed);
        Some(CollectionView {
            mount_id: mount.mount_id,
            revision: mount.current.revision,
            before: mount.current.before,
            after: mount.current.after,
            rows: mount.current.rows.clone(),
            needed,
            loading: reason.is_some_and(|reason| {
                reason != CollectionReason::Refresh || mount.current.rows.is_empty()
            }),
            pending: reads.pending.as_ref().map(|p| (p.id, p.deadline)),
            failed: reads.failed,
        })
    }

    /// Recheck the row and its own revision, independent of unrelated paging.
    pub fn collection_row(
        &self,
        plugin_id: &str,
        mount_id: Id,
        key: &str,
        revision: WireU64,
    ) -> Option<&CollectionRow> {
        self.live_collection(plugin_id, |m| m.mount_id == mount_id)?
            .current
            .rows
            .iter()
            .find(|r| r.row.key == key && r.row.revision == revision)
            .map(|r| &r.row)
    }

    /// The permission of the surface that shows this mount.
    pub(super) fn collection_capability(&self, plugin_id: &str, mount_id: Id) -> Capability {
        match self.live_collection(plugin_id, |m| m.mount_id == mount_id) {
            Some(Mount { panel: Some(_), .. }) => Capability::UiDockPanel,
            _ => Capability::UiSidebar,
        }
    }

    /// Called only by a visible native view after layout, or an explicit retry.
    /// A stale frame cannot load a second page or revive an earlier mount.
    pub fn request_collection(
        &self,
        plugin_id: &str,
        view: &CollectionView,
        reason: CollectionReason,
        anchor: Option<&str>,
    ) -> bool {
        let Some(mount) = self.live_collection(plugin_id, |m| {
            m.mount_id == view.mount_id && m.current.revision == view.revision
        }) else {
            return false;
        };
        let mut reads = mount.reads.borrow_mut();
        if reads.pending.is_some() || reads.failed != view.failed {
            return false;
        }
        let allowed = match reads.failed {
            Some((retry, retryable)) => retryable && reason == retry,
            None => match reads.needed() {
                Some(next) => reason == next,
                None => match reason {
                    CollectionReason::Before => mount.current.before,
                    CollectionReason::After => mount.current.after,
                    _ => false,
                },
            },
        };
        if !allowed {
            return false;
        }
        let anchor = anchor.filter(|key| mount.current.rows.iter().any(|r| r.row.key == *key));
        let cancel = HttpCancel::default();
        let send = || {
            mount
                .cancel
                .link(&cancel)
                .map_err(|_| ErrorCode::Cancelled)?;
            let request_id = Id(next_id()?);
            let request = CollectionRead {
                mount_id: mount.mount_id,
                request_id,
                id: mount.id.clone(),
                data_key: mount.data_key.clone(),
                base_revision: mount.current.revision,
                before: mount.current.before,
                after: mount.current.after,
                reason,
                anchor: mount.current.edge(reason).or(anchor).map(str::to_owned),
                byte_budget: MESSAGE_LIMIT as u32,
            };
            self.client.send_workbench(
                plugin_id,
                HostEvent::CollectionRead { request },
                EventOrigin::Bound {
                    preset: None,
                    installation: mount.binding.installed.installation_id.clone(),
                    digest: mount.binding.installed.digest,
                    request_scope: crate::scope::EventRequest::Work(cancel.clone()),
                },
            )?;
            Ok::<_, ErrorCode>(request_id)
        };
        reads.failed = None;
        match send() {
            Ok(id) => {
                reads.started = true;
                reads.restore = false;
                if reason == CollectionReason::Refresh {
                    reads.refresh = false;
                }
                reads.pending = Some(Pending {
                    id,
                    reason,
                    anchor: anchor.map(str::to_owned),
                    cancel,
                    deadline: Instant::now() + READ_TIMEOUT,
                });
            }
            Err(_) => reads.failed = Some((reason, true)),
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::collection::validate_batch;
    use iris_api::content::COLLECTION_BATCH_ROWS;
    use iris_api::content::TextContent;

    fn row(n: usize) -> CollectionRow {
        CollectionRow {
            key: format!("row-{n}"),
            revision: WireU64(1),
            widgets: vec![Widget::RichText {
                id: "body".into(),
                content: TextContent::plain("文".repeat(n % 121 + 1)),
                max_lines: None,
                expandable: false,
            }],
        }
    }

    fn batch(base: u64, changes: Vec<CollectionChange>) -> CollectionBatch {
        CollectionBatch {
            mount_id: Id(1),
            request_id: Id(10 + base),
            base_revision: WireU64(base),
            revision: WireU64(base + 1),
            changes,
            before: false,
            after: false,
        }
    }

    fn pending(id: Id, reason: CollectionReason) -> Pending {
        Pending {
            id,
            reason,
            anchor: None,
            deadline: Instant::now() + READ_TIMEOUT,
            cancel: HttpCancel::default(),
        }
    }

    fn start(ledger: &Ledger) -> Range {
        let b = batch(
            0,
            vec![CollectionChange::Reset {
                rows: vec![row(0), row(1)],
            }],
        );
        Range::default()
            .stage(
                &b,
                &pending(b.request_id, CollectionReason::Initial),
                ledger,
                "p",
            )
            .unwrap()
    }

    #[test]
    fn one_thousand_rows_stay_bounded_and_recover_the_trimmed_edge() {
        let ledger = Ledger::default();
        let mut current = Range::default();
        let mut total_wire = 0;
        for start in (0..1000).step_by(50) {
            let after = current.edge(CollectionReason::After).map(str::to_owned);
            let mut request = pending(Id(10 + current.revision.0), CollectionReason::After);
            request.anchor = after.clone();
            let mut b = batch(
                current.revision.0,
                vec![CollectionChange::Insert {
                    after,
                    rows: (start..start + 50).map(row).collect(),
                }],
            );
            b.after = start + 50 != 1000;
            b.before = current.before;
            validate_batch(&b).unwrap();
            let reply = iris_api::v2::Reply::Ok {
                ok: vec![HostCommand::CollectionBatch { batch: b.clone() }],
            };
            let wire = iris_core::bounded_json::encode(&reply, MESSAGE_LIMIT).unwrap();
            total_wire += wire.len();
            current = current.stage(&b, &request, &ledger, "p").unwrap();
            assert!(current.rows.len() <= MAX_ROWS);
            assert!(ledger.used(None, Resource::HostBytes) <= MAX_RESIDENT_BYTES as u64);
            assert_eq!(
                current.edge(CollectionReason::After),
                Some(format!("row-{}", start + 49).as_str())
            );
            assert_eq!(current.before, start + 50 > MAX_ROWS);
        }
        assert!(total_wire > MESSAGE_LIMIT);
        assert_eq!(current.edge(CollectionReason::Before), Some("row-744"));
        let mut request = pending(Id(30), CollectionReason::Before);
        request.anchor = Some("row-744".into());
        let mut previous = batch(
            20,
            vec![CollectionChange::Insert {
                after: None,
                rows: (694..744).map(row).collect(),
            }],
        );
        previous.before = true;
        current = current.stage(&previous, &request, &ledger, "p").unwrap();
        assert_eq!(current.edge(CollectionReason::Before), Some("row-694"));
        assert_eq!(current.edge(CollectionReason::After), Some("row-949"));
        assert!(current.after);
        assert_eq!(current.rows[50].row.key, "row-744");
        drop(current);
        assert!(ledger.is_empty());
    }

    #[test]
    fn invalid_tail_and_failed_reservation_leave_prior_items_and_ledger_untouched() {
        let ledger = Ledger::default();
        let current = start(&ledger);
        let old = ledger.used(None, Resource::HostBytes);
        let request = pending(Id(11), CollectionReason::Refresh);
        let mut updated = row(0);
        updated.revision = WireU64(2);
        let mut b = batch(
            1,
            vec![
                CollectionChange::Replace { row: updated },
                CollectionChange::Insert {
                    after: Some("row-0".into()),
                    rows: vec![row(1)],
                },
            ],
        );
        assert!(matches!(
            current.stage(&b, &request, &ledger, "p"),
            Err(ErrorCode::InvalidArgument)
        ));
        assert_eq!(current.rows[0].row.revision, WireU64(1));
        assert_eq!(ledger.used(None, Resource::HostBytes), old);
        b.changes[1] = CollectionChange::Remove {
            key: "missing".into(),
        };
        assert!(matches!(
            current.stage(&b, &request, &ledger, "p"),
            Err(ErrorCode::StaleHandle)
        ));
        assert_eq!(ledger.used(None, Resource::HostBytes), old);
        b.changes[1] = CollectionChange::Remove {
            key: "row-1".into(),
        };
        let cap = ledger
            .reserve("p", &[(Resource::HostBytes, (128 << 20) - old)])
            .unwrap();
        assert!(matches!(
            current.stage(&b, &request, &ledger, "p"),
            Err(ErrorCode::QuotaExceeded)
        ));
        drop(cap);
        assert_eq!(ledger.used(None, Resource::HostBytes), old);
        let mut changed = row(0);
        changed.widgets = vec![Widget::Divider];
        b.changes[0] = CollectionChange::Replace { row: changed };
        assert!(matches!(
            current.stage(&b, &request, &ledger, "p"),
            Err(ErrorCode::InvalidArgument)
        ));
        drop(current);
        assert!(ledger.is_empty());
    }

    #[test]
    fn same_row_revisions_survive_local_edits_and_notify_only_once() {
        let ledger = Ledger::default();
        let mut current = start(&ledger);
        let preserved = current.rows[0].clone();
        let mut reads = Reads {
            started: true,
            pending: Some(pending(Id(11), CollectionReason::Refresh)),
            refresh: true,
            ..Default::default()
        };
        assert!(reads.needed().is_none());
        let mut update = row(1);
        update.revision = WireU64(2);
        update.widgets = vec![Widget::Divider];
        let b = batch(
            1,
            vec![
                CollectionChange::Replace { row: update },
                CollectionChange::Insert {
                    after: Some("row-1".into()),
                    rows: vec![row(2)],
                },
            ],
        );
        assert!(reads.complete(&mut current, &b, &ledger, "p"));
        assert!(!reads.complete(&mut current, &b, &ledger, "p"));
        assert_eq!(reads.needed(), Some(CollectionReason::Refresh));
        assert_eq!(current.rows.len(), 3);
        assert_eq!(current.rows[1].row.revision, WireU64(2));
        assert!(Arc::ptr_eq(&current.rows[0], &preserved));
    }

    #[test]
    fn recover_a_gap_only_once_and_ignore_expired_results() {
        let ledger = Ledger::default();
        let mut current = start(&ledger);
        let mut reads = Reads {
            started: true,
            pending: Some(pending(Id(13), CollectionReason::After)),
            ..Default::default()
        };
        let mut gap = batch(
            3,
            vec![CollectionChange::Remove {
                key: "row-1".into(),
            }],
        );
        assert!(reads.complete(&mut current, &gap, &ledger, "p"));
        assert_eq!(reads.needed(), Some(CollectionReason::Restore));
        reads.pending = Some(pending(Id(14), CollectionReason::Restore));
        reads.restore = false;
        assert!(!reads.complete(&mut current, &gap, &ledger, "p"));
        gap.request_id = Id(14);
        assert!(reads.complete(&mut current, &gap, &ledger, "p"));
        assert!(reads.needed().is_none());
        assert_eq!(reads.failed, Some((CollectionReason::Restore, true)));
        let late = pending(Id(15), CollectionReason::Refresh);
        let token = late.cancel.clone();
        let deadline = late.deadline;
        reads.pending = Some(late);
        assert!(reads.expire(deadline));
        assert!(token.is_cancelled());
        gap.request_id = Id(15);
        assert!(!reads.complete(&mut current, &gap, &ledger, "p"));
        assert_eq!(current.revision, WireU64(1));
    }

    #[test]
    fn repeated_restores_and_edge_only_changes_advance_exactly_one_revision() {
        let ledger = Ledger::default();
        let mut current = start(&ledger);
        let original = current.rows[0].clone();
        for base in 1..=2 {
            let update = batch(
                base,
                vec![CollectionChange::Reset {
                    rows: vec![row(0), row(1)],
                }],
            );
            current = current
                .stage(
                    &update,
                    &pending(update.request_id, CollectionReason::Restore),
                    &ledger,
                    "p",
                )
                .unwrap();
            assert_eq!(current.revision, WireU64(base + 1));
            assert!(Arc::ptr_eq(&current.rows[0], &original));
        }
        let mut edge = batch(3, vec![]);
        edge.after = true;
        let request = pending(edge.request_id, CollectionReason::Refresh);
        current = current.stage(&edge, &request, &ledger, "p").unwrap();
        assert_eq!(current.revision, WireU64(4));
        edge.base_revision = current.revision;
        edge.revision = WireU64(5);
        assert!(matches!(
            current.stage(&edge, &request, &ledger, "p"),
            Err(ErrorCode::StaleHandle)
        ));
        edge.revision = current.revision;
        assert!(current.stage(&edge, &request, &ledger, "p").is_ok());
    }

    #[test]
    fn identical_page_cannot_start_an_autoload_loop() {
        let ledger = Ledger::default();
        let mut current = start(&ledger);
        current.after = true;
        let mut reads = Reads {
            pending: Some(pending(Id(11), CollectionReason::After)),
            ..Default::default()
        };
        let mut b = batch(1, vec![]);
        b.revision = WireU64(1);
        b.after = true;
        assert!(reads.complete(&mut current, &b, &ledger, "p"));
        assert_eq!(reads.failed, Some((CollectionReason::After, true)));
        assert!(reads.needed().is_none());
    }

    #[test]
    fn typed_rows_validate_limits_and_reject_nested_editors_or_unbound_actions() {
        let mut r = row(1);
        for w in [
            Widget::Collection {
                id: "inner".into(),
                data_key: "inner".into(),
                scope: ContentScope::Window,
                follow: None,
            },
            Widget::Input {
                id: "editor".into(),
                label: None,
                value: String::new(),
                placeholder: String::new(),
                secret: false,
                action_id: None,
                visible_when: None,
            },
            Widget::Badge {
                text: "action".into(),
                color: None,
                bg: None,
                icon: None,
                action_id: Some("go".into()),
            },
        ] {
            r.widgets = vec![Widget::Column {
                children: vec![w],
                gap: None,
                visible_when: None,
            }];
            let b = batch(
                0,
                vec![CollectionChange::Reset {
                    rows: vec![r.clone()],
                }],
            );
            assert!(validate_batch(&b).is_err());
        }
        let b = batch(
            0,
            vec![CollectionChange::Reset {
                rows: (0..=COLLECTION_BATCH_ROWS).map(row).collect(),
            }],
        );
        assert_eq!(validate_batch(&b), Err(ErrorCode::QuotaExceeded));
    }

    #[test]
    fn split_actor_reply_mounts_by_window_and_ignores_stale_media() {
        use crate::ui::tests::{
            TestDir, activate_ws, build_plugin_zip_with_events, single_reply_wat, wait,
        };
        use iris_api::{SidebarPanel, SidebarSection};
        const PID: &str = "test.collection";
        let dir = TestDir::new("collection-window");
        let panel = |key: &str| HostCommand::SetSidebar {
            panel: Some(Box::new(SidebarPanel {
                title: "Panel".into(),
                sections: vec![SidebarSection {
                    heading: String::new(),
                    widgets: vec![Widget::Collection {
                        id: "list".into(),
                        data_key: key.into(),
                        scope: ContentScope::Media,
                        follow: None,
                    }],
                    collapsible: false,
                    collapsed: false,
                }],
                timer: None,
            })),
        };
        let mut commands = vec![panel("current"); 40];
        commands[0] = panel("overwritten");
        // One response crosses the poll boundary. Only its final adopted
        // declaration may request data and the second poll must not reset it.
        let reply = serde_json::to_string(&iris_api::v2::Reply::Ok { ok: commands }).unwrap();
        let archive = build_plugin_zip_with_events(
            PID,
            &[Capability::UiSidebar],
            &single_reply_wat(&reply),
            &["content"],
        );
        let host = crate::open_host_with_bundled_package(&dir.0, PID, &archive).unwrap();
        let (mut left, _wake_left) = host.open_window(&[], "");
        activate_ws(&mut left, PID);
        wait(|| left.client().queued_commands() == 40);
        assert!(left.poll().dirty.sidebar);
        assert_eq!(left.client().queued_commands(), 8);
        let first = left.collection(PID, None, "list").unwrap();
        assert_eq!(first.needed, Some(CollectionReason::Initial));
        assert_eq!(left.slots[PID].collections[&None].data_key, "current");
        left.poll();
        assert_eq!(
            left.collection(PID, None, "list").unwrap().mount_id,
            first.mount_id
        );

        let (mut right, _wake_right) = host.open_window(&[], "");
        activate_ws(&mut right, PID);
        wait(|| {
            right.poll();
            right.collection(PID, None, "list").is_some()
        });
        let second = right.collection(PID, None, "list").unwrap();
        assert_ne!(first.mount_id, second.mount_id);
        assert!(!right.request_collection(PID, &first, CollectionReason::Initial, None));
        assert!(left.request_collection(PID, &first, CollectionReason::Initial, None));
        assert!(!left.request_collection(PID, &first, CollectionReason::Initial, None));
        let request_token = |window: &WindowSession| {
            window.slots[PID].collections[&None]
                .reads
                .borrow()
                .pending
                .as_ref()
                .unwrap()
                .cancel
                .clone()
        };
        let left_read = request_token(&left);
        let (request, _) = left.collection(PID, None, "list").unwrap().pending.unwrap();
        let mut b = batch(0, vec![CollectionChange::Reset { rows: vec![row(0)] }]);
        b.mount_id = first.mount_id;
        b.request_id = request;
        let cmd = HostCommand::CollectionBatch { batch: b };
        let mut dirty = DirtySlots::default();
        let right_generation = right.generation();
        right
            .slots
            .get_mut(PID)
            .unwrap()
            .receive_collection(right_generation, &cmd, &mut dirty);
        assert!(!dirty.sidebar);
        left.advance_seek().unwrap();
        assert!(!left_read.is_cancelled());
        let left_generation = left.generation();
        left.slots
            .get_mut(PID)
            .unwrap()
            .receive_collection(left_generation, &cmd, &mut dirty);
        assert!(dirty.sidebar);
        assert!(
            left.collection_row(PID, first.mount_id, "row-0", WireU64(1))
                .is_some()
        );
        assert!(
            left.collection_row(PID, first.mount_id, "row-0", WireU64(2))
                .is_none()
        );
        left.advance_media().unwrap();
        assert!(
            left_read.is_cancelled(),
            "media scope invalidates before the next poll"
        );
        assert!(left.collection(PID, None, "list").is_none());
        left.poll();
        assert!(
            left.collection_row(PID, first.mount_id, "row-0", WireU64(1))
                .is_none()
        );
        // The fixture replies to the read with the same 40 declarations.
        // "current" -> "overwritten" -> "current" occurs in one poll.
        // Earlier work must stop even though the final panel is identical.
        right.poll();
        assert!(right.request_collection(PID, &second, CollectionReason::Initial, None));
        let old_read = request_token(&right);
        let old_request = right
            .collection(PID, None, "list")
            .unwrap()
            .pending
            .unwrap()
            .0;
        wait(|| right.client().queued_commands() == 40);
        right.poll();
        let remounted = right.collection(PID, None, "list").unwrap();
        assert_ne!(second.mount_id, remounted.mount_id);
        assert!(old_read.is_cancelled());
        assert!(!right.request_collection(PID, &second, CollectionReason::Initial, None));
        right.poll();
        assert_eq!(
            right.collection(PID, None, "list").unwrap().mount_id,
            remounted.mount_id
        );
        assert!(right.request_collection(PID, &remounted, CollectionReason::Initial, None));
        let current_read = request_token(&right);
        let stale = HostCommand::CollectionError {
            mount_id: second.mount_id,
            request_id: old_request,
            retryable: false,
        };
        let mut dirty = DirtySlots::default();
        right
            .slots
            .get_mut(PID)
            .unwrap()
            .receive_collection(right_generation, &stale, &mut dirty);
        assert!(!dirty.sidebar);
        assert!(
            right
                .collection(PID, None, "list")
                .unwrap()
                .pending
                .is_some()
        );
        assert!(!current_read.is_cancelled());
        right.slots.get_mut(PID).unwrap().clear_component();
        assert!(current_read.is_cancelled());
        assert!(right.collection(PID, None, "list").is_none());
        assert!(!right.request_collection(PID, &remounted, CollectionReason::Initial, None));
    }

    #[test]
    fn a_dock_panel_list_lives_and_dies_with_its_panel() {
        use crate::ui::tests::{
            TestDir, activate_ws, build_plugin_zip_with, single_reply_wat, wait,
        };
        use iris_api::content::{ContentTarget, TextAction};
        const PID: &str = "test.panel-list";
        let dir = TestDir::new("collection-panel");
        let archive = build_plugin_zip_with(
            PID,
            &[Capability::UiDockPanel],
            &single_reply_wat(r#"{"ok":[]}"#),
            serde_json::json!({
                "subscribe_events": ["dock_panel", "content"],
                "dock_panels": [{"id": "one", "title": "One"}, {"id": "two", "title": "Two"}]
            }),
        );
        let host = crate::open_host_with_bundled_package(&dir.0, PID, &archive).unwrap();
        let (mut window, _wake) = host.open_window(&[], "");
        activate_ws(&mut window, PID);
        wait(|| {
            window.poll();
            window.enabled(PID)
        });
        let one = window.open_panel(PID, "one").unwrap();
        let two = window.open_panel(PID, "two").unwrap();
        let show = |window: &mut WindowSession, panel: Id, revision: u64, key: &str| {
            let widgets = [Widget::Collection {
                id: "list".into(),
                data_key: key.into(),
                scope: ContentScope::Window,
                follow: None,
            }];
            let generation = window.generation();
            let slot = window.slots.get_mut(PID).unwrap();
            window
                .panels
                .get_mut()
                .mounts
                .get_mut(&panel)
                .unwrap()
                .declare(&slot.binding, WireU64(revision), &widgets, generation);
            slot.adopt_panel(panel, &widgets, generation);
            let mut dirty = DirtySlots {
                panels: true,
                ..DirtySlots::default()
            };
            window.reconcile_collections(&mut dirty);
        };
        let mount = |window: &WindowSession, panel: Id| {
            window
                .collection(PID, Some(panel), "list")
                .map(|view| view.mount_id)
        };
        let binding = window.binding(PID).unwrap().clone();
        window
            .slots
            .entry(PID.into())
            .or_insert_with(|| Slots::new(binding));
        show(&mut window, one, 1, "a");
        show(&mut window, two, 1, "a");
        let view = window.collection(PID, Some(one), "list").unwrap();
        assert_ne!(Some(view.mount_id), mount(&window, two));
        assert!(window.collection(PID, None, "list").is_none());
        assert!(window.request_collection(PID, &view, CollectionReason::Initial, None));
        let (request, _) = window
            .collection(PID, Some(one), "list")
            .unwrap()
            .pending
            .unwrap();
        let mut first = row(0);
        first.widgets.push(
            serde_json::from_value(
                serde_json::json!({"kind": "button", "label": "Pick", "action_id": "pick"}),
            )
            .unwrap(),
        );
        let mut b = batch(0, vec![CollectionChange::Reset { rows: vec![first] }]);
        b.mount_id = view.mount_id;
        b.request_id = request;
        let mut dirty = DirtySlots::default();
        let generation = window.generation();
        window.slots.get_mut(PID).unwrap().receive_collection(
            generation,
            &HostCommand::CollectionBatch { batch: b },
            &mut dirty,
        );
        assert!(dirty.panels && !dirty.sidebar);
        // Refreshing rows already on screen is silent; paging is not.
        for (reason, loading) in [
            (CollectionReason::Refresh, false),
            (CollectionReason::After, true),
        ] {
            let slot = window.slots.get_mut(PID).unwrap();
            let live = slot.collections.get_mut(&Some(one)).unwrap();
            live.reads.borrow_mut().pending = Some(pending(Id(90), reason));
            let shown = window.collection(PID, Some(one), "list").unwrap();
            assert_eq!(shown.loading, loading);
            let slot = window.slots.get_mut(PID).unwrap();
            let live = slot.collections.get_mut(&Some(one)).unwrap();
            live.reads.borrow_mut().pending = None;
        }
        // The permission of the surface showing the row decides, not UiSidebar.
        let owner = window.content_owner(PID).unwrap();
        let target = ContentTarget::Row {
            mount_id: view.mount_id,
            key: "row-0".into(),
            revision: WireU64(1),
            widget_id: None,
        };
        let seek = TextAction::Seek { seconds: 1. };
        assert!(!window.content_action_allowed(PID, &owner, &target, &seek));
        let pick = TextAction::Plugin {
            action_id: "pick".into(),
        };
        assert!(window.content_action_allowed(PID, &owner, &target, &pick));

        // Other widgets may change around the list without reloading it.
        show(&mut window, one, 2, "a");
        assert_eq!(mount(&window, one), Some(view.mount_id));
        // Another data key is another list.
        show(&mut window, one, 3, "b");
        assert_ne!(mount(&window, one), Some(view.mount_id));
        assert!(
            window
                .collection_row(PID, view.mount_id, "row-0", WireU64(1))
                .is_none()
        );
        // Clearing the sidebar leaves the panels alone.
        window.slots.get_mut(PID).unwrap().clear_component();
        assert!(mount(&window, one).is_some());
        window.close_panel(one);
        window.reconcile_collections(&mut DirtySlots::default());
        assert!(mount(&window, one).is_none());
        assert!(mount(&window, two).is_some());
    }
}
