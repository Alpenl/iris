//! Host-issued request identity, pagination and independently cancellable work.
use super::{
    instance::next_id,
    ledger::{Ledger, Reservation, Resource},
};
use iris_api::v2::{
    ErrorCode, Id,
    source::{PlaylistEntry, ResolvedMedia, SourcePage},
};
use iris_base::net::http_client::HttpCancel;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Maximum simultaneous source views in one host window.
pub const MAX_SOURCE_VIEWS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowseTarget {
    pub source: String,
    pub folder: Option<String>,
    pub query: Option<String>,
    pub filters: BTreeMap<String, String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestTarget {
    Browse {
        view: Id,
        cursor: Option<String>,
    },
    Resolve {
        source: String,
        entry: String,
        variant: Option<String>,
        /// Keep the current relay until a replacement has passed admission checks.
        next_media: bool,
    },
    Url {
        url: String,
    },
}
pub struct RequestTicket {
    pub id: Id,
    pub owner: String,
    pub generation: Id,
    pub target: RequestTarget,
    pub cancel: HttpCancel,
    _lease: Reservation,
}
impl RequestTicket {
    /// Source request budget shared by the host admission check and window timers.
    pub const TIMEOUT: Duration = Duration::from_secs(30);

    fn pending_page(&self) -> (Id, Instant) {
        (self.id, Instant::now() + Self::TIMEOUT)
    }
}

struct View {
    owner: String,
    generation: Id,
    target: BrowseTarget,
    pending: Option<(Id, Instant)>,
    next: Option<String>,
    revision: Option<String>,
    entries: BTreeMap<String, (Option<String>, iris_api::SourceEntryKind, bool)>,
    cursors: BTreeSet<String>,
    _lease: Reservation,
}
/// A delivered page retains accounting until its visible row data is dropped.
pub struct AcceptedPage {
    pub view: Id,
    pub append: bool,
    pub page: SourcePage,
    pub lease: SourcePageLease,
}
/// Visible directory rows can outlive the producing request and its browse view.
#[derive(Clone)]
pub struct SourcePageLease(Arc<Reservation>);

impl std::fmt::Debug for SourcePageLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourcePageLease").finish_non_exhaustive()
    }
}

/// Accounting for the playable summaries retained after page leases are dropped.
/// The owner is inherited from a verified page, never supplied by the guest.
pub struct PlaylistBudget {
    lease: Reservation,
    bytes: usize,
}

impl SourcePageLease {
    pub fn playlist_budget(&self) -> Result<PlaylistBudget, ErrorCode> {
        PlaylistBudget::from_owner(&self.0)
    }
}

impl PlaylistBudget {
    pub(crate) fn from_owner(owner: &Reservation) -> Result<Self, ErrorCode> {
        Ok(Self {
            lease: owner.sibling()?,
            bytes: 0,
        })
    }

    /// Reserve before appending a page of summaries. Account for vector growth,
    /// source row identities, strings and serialized metadata (including cover headers).
    pub fn charge(&mut self, entries: &[PlaylistEntry], row_bytes: usize) -> Result<(), ErrorCode> {
        const MAX_BYTES: usize = 16 * 1024 * 1024;
        if entries.is_empty() && row_bytes == 0 {
            return Ok(());
        }
        let json_bytes = crate::json_len(entries, MAX_BYTES)?;
        let cost = json_bytes
            .saturating_add(std::mem::size_of_val(entries))
            .saturating_add(row_bytes)
            .saturating_mul(2);
        let bytes = self.bytes.saturating_add(cost);
        if bytes > MAX_BYTES {
            return Err(ErrorCode::QuotaExceeded);
        }
        self.lease.extend(&[(Resource::HostBytes, cost as u64)])?;
        self.bytes = bytes;
        Ok(())
    }
}

pub(crate) struct SourceRequests {
    ledger: Ledger,
    pending: BTreeMap<Id, Arc<RequestTicket>>,
    active: BTreeMap<Id, Weak<RequestTicket>>,
    views: BTreeMap<Id, View>,
}
impl SourceRequests {
    pub(crate) fn new(ledger: Ledger) -> Self {
        Self {
            ledger,
            pending: BTreeMap::new(),
            active: BTreeMap::new(),
            views: BTreeMap::new(),
        }
    }
    pub(crate) fn in_flight_count(&self, owner: &str) -> usize {
        self.active
            .values()
            .filter_map(Weak::upgrade)
            .filter(|ticket| ticket.owner == owner && !ticket.cancel.is_cancelled())
            .count()
    }
    /// One table belongs to a host window. Source membership is checked by the
    /// manager before this method; plugins never allocate their own request IDs.
    pub(crate) fn open_view(
        &mut self,
        owner: &str,
        generation: Id,
        target: BrowseTarget,
    ) -> Result<(Id, Arc<RequestTicket>), ErrorCode> {
        if self.views.len() >= MAX_SOURCE_VIEWS {
            return Err(ErrorCode::Backpressure);
        }
        super::validation::identifier(&target.source)?;
        for value in target.folder.iter().chain(target.query.iter()) {
            super::validation::text(value, 4096)?;
        }
        if target.filters.len() > 16 {
            return Err(ErrorCode::QuotaExceeded);
        }
        for (key, value) in &target.filters {
            super::validation::identifier(key)?;
            super::validation::text(value, 1024)?;
        }
        let lease = self.ledger.reserve(
            owner,
            &[(Resource::Handle, 1), (Resource::HostBytes, 65536)],
        )?;
        let view = Id(next_id()?);
        let request = self.issue(
            owner,
            generation,
            RequestTarget::Browse { view, cursor: None },
        )?;
        self.views.insert(
            view,
            View {
                owner: owner.into(),
                generation,
                target,
                pending: Some(request.pending_page()),
                next: None,
                revision: None,
                entries: BTreeMap::new(),
                cursors: BTreeSet::new(),
                _lease: lease,
            },
        );
        Ok((view, request))
    }
    pub(crate) fn target(&self, owner: &str, view: Id) -> Result<&BrowseTarget, ErrorCode> {
        let view = self.views.get(&view).ok_or(ErrorCode::StaleHandle)?;
        if view.owner != owner {
            return Err(ErrorCode::Denied);
        }
        Ok(&view.target)
    }
    pub(crate) fn next_page(
        &mut self,
        owner: &str,
        view: Id,
        cursor: &str,
    ) -> Result<Arc<RequestTicket>, ErrorCode> {
        let state = self.views.get(&view).ok_or(ErrorCode::StaleHandle)?;
        if state.owner != owner {
            return Err(ErrorCode::Denied);
        }
        if state.pending.is_some() {
            return Err(ErrorCode::Backpressure);
        }
        if state.next.as_deref() != Some(cursor) {
            return Err(ErrorCode::StaleHandle);
        }
        let request = self.issue(
            owner,
            state.generation,
            RequestTarget::Browse {
                view,
                cursor: Some(cursor.into()),
            },
        )?;
        self.views
            .get_mut(&view)
            .ok_or(ErrorCode::StaleHandle)?
            .pending = Some(request.pending_page());
        Ok(request)
    }
    pub(crate) fn issue(
        &mut self,
        owner: &str,
        generation: Id,
        target: RequestTarget,
    ) -> Result<Arc<RequestTicket>, ErrorCode> {
        self.active.retain(|_, request| request.strong_count() > 0);
        if self.active.len() >= 128
            || self
                .active
                .values()
                .filter_map(Weak::upgrade)
                .filter(|r| r.owner == owner)
                .count()
                >= 32
        {
            return Err(ErrorCode::Backpressure);
        }
        match &target {
            RequestTarget::Resolve {
                source,
                entry,
                variant,
                ..
            } => {
                super::validation::identifier(source)?;
                super::validation::text(entry, 4096)?;
                if let Some(value) = variant {
                    super::validation::text(value, 256)?;
                }
            }
            RequestTarget::Url { url } => {
                super::network::normalize_url(url, super::network::TransportKind::Http)?;
            }
            RequestTarget::Browse { .. } => {}
        }
        let lease = self.ledger.reserve(
            owner,
            &[(Resource::Handle, 1), (Resource::HostBytes, 65536)],
        )?;
        let ticket = Arc::new(RequestTicket {
            id: Id(next_id()?),
            owner: owner.into(),
            generation,
            target,
            cancel: HttpCancel::default(),
            _lease: lease,
        });
        self.pending.insert(ticket.id, ticket.clone());
        self.active.insert(ticket.id, Arc::downgrade(&ticket));
        Ok(ticket)
    }
    pub(crate) fn checked(
        &self,
        owner: &str,
        id: Id,
        generation: Id,
    ) -> Result<&Arc<RequestTicket>, ErrorCode> {
        let request = self.pending.get(&id).ok_or(ErrorCode::StaleHandle)?;
        if request.owner != owner {
            return Err(ErrorCode::Denied);
        }
        if request.generation != generation || request.cancel.is_cancelled() {
            return Err(ErrorCode::StaleHandle);
        }
        Ok(request)
    }
    pub(crate) fn accept_page(
        &mut self,
        owner: &str,
        id: Id,
        generation: Id,
        mut page: SourcePage,
    ) -> Result<AcceptedPage, ErrorCode> {
        super::validation::page(&page)?;
        let request = self.checked(owner, id, generation)?;
        let RequestTarget::Browse { view, cursor } = &request.target else {
            return Err(ErrorCode::BadState);
        };
        let (view, cursor) = (*view, cursor.clone());
        let append = cursor.is_some();
        let state = self.views.get_mut(&view).ok_or(ErrorCode::StaleHandle)?;
        let canonicalize_root =
            !append && state.target.folder.is_none() && page.folder_id.is_some();
        let (pending, deadline) = state.pending.ok_or(ErrorCode::StaleHandle)?;
        if pending != id
            || state.target.source != page.source_id
            || (!canonicalize_root && state.target.folder != page.folder_id)
        {
            return Err(ErrorCode::Denied);
        }
        // Expire before changing the view. Once accepted, a queued page is
        // final even if the window takes another turn to process its inbox.
        if Instant::now() >= deadline {
            return Err(ErrorCode::Timeout);
        }
        if page
            .next_page
            .as_ref()
            .is_some_and(|s| state.cursors.contains(s) || Some(s) == cursor.as_ref())
        {
            return Err(ErrorCode::InvalidArgument);
        }
        if append && page.revision != state.revision {
            return Err(ErrorCode::StaleHandle);
        }
        // Check the *target* before deduplicating a repeated directory row.
        // Distinct row IDs may legitimately share one playable media ID.
        let mut seen_in_page = BTreeMap::new();
        let mut unique = Vec::with_capacity(page.entries.len());
        for entry in page.entries {
            let target = (
                entry.playback_id.clone().filter(|id| id != &entry.id),
                entry.kind,
                entry.is_playable(),
            );
            if let Some(previous) = state
                .entries
                .get(&entry.id)
                .or_else(|| seen_in_page.get(&entry.id))
            {
                if previous != &target {
                    return Err(ErrorCode::InvalidArgument);
                }
                continue;
            }
            seen_in_page.insert(entry.id.clone(), target);
            unique.push(entry);
        }
        page.entries = unique;
        if state.entries.len() + page.entries.len() > 10_000 {
            return Err(ErrorCode::QuotaExceeded);
        }
        let estimated = estimate_page_bytes(&page)?;
        let lease = self
            .ledger
            .reserve(owner, &[(Resource::HostBytes, estimated * 32)])?;
        let cost: usize = page
            .entries
            .iter()
            .map(|entry| entry.id.len() + entry.playback_id.as_ref().map_or(0, String::len) + 160)
            .sum::<usize>()
            + page.next_page.as_ref().map_or(0, |s| s.len() + 128)
            + if append {
                0
            } else {
                page.revision.as_ref().map_or(0, String::len)
            };
        state._lease.extend(&[(Resource::HostBytes, cost as u64)])?;
        if canonicalize_root {
            state.target.folder = page.folder_id.clone();
        }
        if !append {
            state.revision.clone_from(&page.revision);
        }
        state.entries.extend(seen_in_page);
        if let Some(cursor) = cursor {
            state.cursors.insert(cursor);
        }
        state.next = page.next_page.clone();
        state.pending = None;
        self.pending.remove(&id);
        Ok(AcceptedPage {
            view,
            append,
            page,
            lease: SourcePageLease(Arc::new(lease)),
        })
    }
    /// The prepared playback job keeps the returned ticket through its
    /// actual terminal state; removing an index does not release a worker's quota.
    pub(crate) fn take_playback(
        &mut self,
        owner: &str,
        id: Id,
        generation: Id,
        media: &ResolvedMedia,
    ) -> Result<Arc<RequestTicket>, ErrorCode> {
        let request = self.checked(owner, id, generation)?;
        if matches!(request.target, RequestTarget::Browse { .. }) {
            return Err(ErrorCode::BadState);
        }
        // Keep the ticket pending until the selected row matches the requested
        // media. On a contract violation plugin cleanup must notify this request.
        super::validation::playlist_selection(media, Some(&request.target))?;
        self.pending.remove(&id).ok_or(ErrorCode::StaleHandle)
    }
    pub(crate) fn fail(&mut self, owner: &str, id: Id, generation: Id) -> Result<(), ErrorCode> {
        self.checked(owner, id, generation)?;
        self.cancel(id);
        Ok(())
    }
    pub(crate) fn cancel_request(&mut self, owner: &str, id: Id) -> Result<bool, ErrorCode> {
        let request = self
            .active
            .get(&id)
            .and_then(Weak::upgrade)
            .filter(|r| r.owner == owner)
            .ok_or(ErrorCode::StaleHandle)?;
        Ok(self.cancel(request.id))
    }
    // A queued send or playback job can outlive cancellation. Keep accounting
    // for it, but only the first cancellation can produce a terminal notice.
    fn cancel(&mut self, id: Id) -> bool {
        let first = self
            .active
            .get(&id)
            .and_then(Weak::upgrade)
            .is_some_and(|request| request.cancel.cancel());
        if let Some(request) = self.pending.remove(&id)
            && let RequestTarget::Browse { view, cursor } = &request.target
        {
            // Only an append has an accepted cursor to retry. A first page
            // can fail after its installation has already been removed.
            if cursor.is_none() {
                self.views.remove(view);
            } else if let Some(state) = self.views.get_mut(view) {
                state.pending = None;
            }
        }
        first
    }
    pub(crate) fn close_view(&mut self, owner: &str, view: Id) -> Result<Vec<Id>, ErrorCode> {
        self.target(owner, view)?;
        let mut ids: Vec<_> = self
            .active
            .iter()
            .filter_map(|(id, r)| r.upgrade().map(|r| (*id, r)))
            .filter_map(|(id, r)| match &r.target {
                RequestTarget::Browse { view: v, .. } if *v == view => Some(id),
                _ => None,
            })
            .collect();
        ids.retain(|id| self.cancel(*id));
        self.views.remove(&view);
        Ok(ids)
    }
    pub(crate) fn cancel_resolves(&mut self, owner: &str) -> Vec<Id> {
        let mut ids: Vec<_> = self
            .active
            .iter()
            .filter_map(|(id, r)| {
                r.upgrade()
                    .filter(|r| {
                        r.owner == owner
                            && matches!(
                                r.target,
                                RequestTarget::Resolve { .. } | RequestTarget::Url { .. }
                            )
                    })
                    .map(|_| *id)
            })
            .collect();
        ids.retain(|id| self.cancel(*id));
        ids
    }
    pub(crate) fn cancel_owner(&mut self, owner: &str) -> Vec<Id> {
        let mut ids: Vec<_> = self
            .active
            .iter()
            .filter_map(|(id, r)| r.upgrade().filter(|r| r.owner == owner).map(|_| *id))
            .collect();
        ids.retain(|id| self.cancel(*id));
        self.views.retain(|_, view| view.owner != owner);
        ids
    }
}

fn estimate_page_bytes(page: &SourcePage) -> Result<u64, ErrorCode> {
    let mut total: usize = 128
        + page.source_id.len()
        + page.title.len()
        + page.revision.as_ref().map_or(0, String::len)
        + page.folder_id.as_ref().map_or(0, String::len)
        + page.parent_id.as_ref().map_or(0, String::len)
        + page.next_page.as_ref().map_or(0, String::len)
        + page.auth_hint.as_ref().map_or(0, String::len);
    for entry in page.entries.iter().chain(&page.siblings) {
        total = total
            .saturating_add(160)
            .saturating_add(entry.id.len())
            .saturating_add(entry.playback_id.as_ref().map_or(0, String::len))
            .saturating_add(entry.name.len())
            .saturating_add(entry.subtitle.as_ref().map_or(0, String::len))
            .saturating_add(entry.badge.as_ref().map_or(0, String::len))
            .saturating_add(entry.description.as_ref().map_or(0, String::len));
        if let Some(details) = &entry.details {
            total = total.saturating_add(crate::json_len(details, iris_api::v2::MESSAGE_LIMIT)?);
        }
        for action in &entry.actions {
            total = total
                .saturating_add(32)
                .saturating_add(action.id.len())
                .saturating_add(action.label.len())
                .saturating_add(action.icon.as_ref().map_or(0, String::len));
        }
        for v in &entry.variants {
            total = total
                .saturating_add(32)
                .saturating_add(v.id.len())
                .saturating_add(v.label.len());
        }
        if let Some(thumb) = &entry.thumbnail {
            total = total.saturating_add(64).saturating_add(thumb.url.len());
            for (k, v) in &thumb.headers {
                total = total
                    .saturating_add(8)
                    .saturating_add(k.len())
                    .saturating_add(v.len());
            }
        }
        if total > iris_api::v2::MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    for filter in &page.filters {
        total = total
            .saturating_add(64)
            .saturating_add(filter.id.len())
            .saturating_add(filter.label.len())
            .saturating_add(filter.selected.as_ref().map_or(0, String::len));
        for opt in &filter.options {
            total = total
                .saturating_add(32)
                .saturating_add(opt.value.len())
                .saturating_add(opt.label.len());
        }
        if total > iris_api::v2::MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    for crumb in &page.breadcrumbs {
        total = total
            .saturating_add(32)
            .saturating_add(crumb.label.len())
            .saturating_add(crumb.folder_id.as_ref().map_or(0, String::len));
        if total > iris_api::v2::MESSAGE_LIMIT {
            return Err(ErrorCode::QuotaExceeded);
        }
    }
    Ok(total as u64)
}
impl Drop for SourceRequests {
    fn drop(&mut self) {
        for request in self.active.values().filter_map(Weak::upgrade) {
            request.cancel.cancel();
        }
    }
}
impl Drop for RequestTicket {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(test)]
mod tests;
