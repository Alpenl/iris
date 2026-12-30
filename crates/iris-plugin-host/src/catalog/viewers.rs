//! Selection for a content surface in one authorized source view. Discovery
//! never guesses a file format or opens a module. A presentation decision is
//! independent of the application's read handle. No locator, credential or
//! general-purpose byte reader is exposed to a guest.
use super::LocalTrust;
use crate::{
    Capability, HostSupport, Unavailable,
    grants::{Access, Binding, Requester, Scope},
    install::{SelectedRelease, verified_release},
    manifest::{ManifestIndex, Registration, ViewerSurface},
    session::{Call, Session},
};
use iris_api::v2::{ErrorCode, ViewerSpec};
use iris_base::rt::CancelToken;
use iris_core::resource::{ReadError, ReadPurpose, ReadScope, ResourceId};
use std::{
    collections::BTreeSet,
    ops::Range,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

/// One mounted page or explicit local selection. Supply only the already
/// authorized identities from that view. On refresh replace the directory,
/// even if every item on the new page happens to have the same identity.
pub struct Directory {
    scope: Scope,
    entries: BTreeSet<ResourceId>,
    cancel: CancelToken,
}

impl Directory {
    pub fn new(
        scope: Scope,
        entries: impl IntoIterator<Item = ResourceId>,
    ) -> Result<Self, ErrorCode> {
        const MAX_ITEMS: usize = 10_000;
        let Scope::Normal { profile, .. } = scope else {
            return Err(ErrorCode::Denied);
        };
        if profile == 0 {
            return Err(ErrorCode::Denied);
        }
        let mut source = None;
        let mut page = BTreeSet::new();
        for (position, id) in entries.into_iter().enumerate() {
            if position >= MAX_ITEMS {
                return Err(ErrorCode::QuotaExceeded);
            }
            let authority = (id.source, id.account);
            if id.profile != profile || source.is_some_and(|prior| prior != authority) {
                return Err(ErrorCode::Denied);
            }
            source = Some(authority);
            page.insert(id);
        }
        Ok(Self {
            scope,
            entries: page,
            cancel: CancelToken::new(),
        })
    }

    /// Capture metadata from the selected row. This constrains any subsequent
    /// read but neither requests bytes nor grants access to adjacent entries.
    pub fn open(&self, id: ResourceId, size: u64, expires: Instant) -> Result<Input, ErrorCode> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if !self.entries.contains(&id) {
            return Err(ErrorCode::Denied);
        }
        let bounds = ReadScope::new(size, ReadPurpose::Open, 0..size, expires, Instant::now())
            .map_err(|_| ErrorCode::Timeout)?;
        let serial = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| ErrorCode::QuotaExceeded)?;
        Ok(Input {
            scope: self.scope,
            id,
            bounds,
            serial,
            cancel: self.cancel.child().map_err(|_| ErrorCode::Cancelled)?,
        })
    }

    pub fn revoke(&self) {
        self.cancel.cancel();
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        self.revoke();
    }
}

/// One opening in one window. Attach the source's withdrawal callback to
/// this token. Dropping an input cancels its own work and leaves siblings live.
pub struct Input {
    scope: Scope,
    id: ResourceId,
    bounds: ReadScope,
    serial: u64,
    cancel: CancelToken,
}

impl Input {
    pub fn scope(&self) -> Scope {
        self.scope
    }
    pub fn identity(&self) -> &ResourceId {
        &self.id
    }
    pub fn size(&self) -> u64 {
        self.bounds.range().end
    }
    pub fn expires(&self) -> Instant {
        self.bounds.expires()
    }
    pub fn token(&self) -> &CancelToken {
        &self.cancel
    }
    pub fn current(&self) -> bool {
        !self.cancel.is_cancelled() && self.bounds.check(Instant::now()).is_ok()
    }

    /// Inert declarations only. A subscription denotes an interaction surface,
    /// never evidence that the package can interpret this particular input.
    pub fn offers(&self, index: &ManifestIndex) -> Vec<Offer> {
        if !self.current() {
            return Vec::new();
        }
        let mut offers = Vec::new();
        let access = |capability| {
            Access::local(capability, Requester::User, self.serial, self.id.revision)
                .with_source(self.id.source, self.id.account)
        };
        for (owner, manifest) in index.declarations() {
            if crate::manifest::supports_viewer(manifest)
                && let Some(spec) = &manifest.viewer
            {
                offers.push(Offer {
                    owner: owner.clone(),
                    kind: Kind::Reader(spec.clone()),
                    access: access(Capability::ReadSelectedResource),
                    input: self.cancel.clone(),
                });
            }
        }
        for surface in [
            ViewerSurface::Sidebar,
            ViewerSurface::Dock,
            ViewerSurface::Modal,
        ] {
            offers.extend(index.content_viewers(surface).map(|owner| Offer {
                owner: owner.clone(),
                kind: Kind::Panel(surface),
                access: access(surface.capability()),
                input: self.cancel.clone(),
            }));
        }
        offers
    }
}

impl Drop for Input {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone)]
enum Kind {
    Panel(ViewerSurface),
    Reader(ViewerSpec),
}

/// One explicit choice. A declaration, label, or a second opening of the same
/// object cannot stand in for the installation and input originally offered.
#[derive(Clone)]
pub struct Offer {
    owner: Registration,
    kind: Kind,
    access: Access,
    input: CancelToken,
}

impl Offer {
    pub fn owner(&self) -> &Registration {
        &self.owner
    }
    pub fn surface(&self) -> Option<ViewerSurface> {
        match &self.kind {
            Kind::Panel(surface) => Some(*surface),
            Kind::Reader(_) => None,
        }
    }
    pub fn viewer(&self) -> Option<&ViewerSpec> {
        match &self.kind {
            Kind::Reader(spec) => Some(spec),
            Kind::Panel(_) => None,
        }
    }
    pub fn capability(&self) -> Capability {
        self.access.capability
    }
    pub fn access(&self) -> Access {
        self.access
    }

    /// Use a fresh selection from the active profile for each UI action.
    /// This identity check does not verify release trust or capability grants.
    pub fn current(
        &self,
        index: &ManifestIndex,
        selected: &SelectedRelease,
        input: &Input,
    ) -> bool {
        self.input.same_token(input.token())
            && input.current()
            && selected.matches_registration(&self.owner)
            && index.get(&self.owner).is_some()
    }

    /// Only after the user chose this surface and independently granted it.
    /// The caller supplies the actual available presentation facilities.
    pub fn bind(
        &self,
        index: &ManifestIndex,
        session: &mut Session,
        host: HostSupport<'_>,
        selected: &SelectedRelease,
        trust: &LocalTrust,
        input: &Input,
    ) -> Result<Viewer, ErrorCode> {
        let surface = self.surface().ok_or(ErrorCode::Denied)?;
        if !self.current(index, selected, input) {
            return Err(ErrorCode::StaleHandle);
        }
        if !trusted(trust, selected) {
            return Err(ErrorCode::Denied);
        }
        index
            .resolve(&self.owner, session, host)
            .and_then(|contributions| contributions.viewer(surface))
            .map_err(|error| match error {
                Unavailable::Runtime | Unavailable::Unsupported(_) | Unavailable::Missing => {
                    ErrorCode::Unsupported
                }
                _ => ErrorCode::Denied,
            })?;
        let binding = session.bind(index, self.access)?;
        let call = session.begin(index, &binding, input.scope, self.access, input.expires())?;
        if input.token().link(call.cancel_token()).is_err() {
            session.cancel(&call);
            return Err(ErrorCode::Cancelled);
        }
        let viewer = Viewer {
            offer: self.clone(),
            selected: selected.clone(),
            trust: trust.clone(),
            binding,
            call,
        };
        if !viewer.active(index, session, input) {
            session.cancel(&viewer.call);
            return Err(ErrorCode::StaleHandle);
        }
        Ok(viewer)
    }
}

pub(crate) fn trusted(trust: &LocalTrust, selected: &SelectedRelease) -> bool {
    verified_release(trust, selected.id(), selected.version(), selected.sha256())
        .is_ok_and(|release| &release.source == selected.source())
}

/// A single pending display operation. A host worker may observe cancellation,
/// but only the owning session can commit the result.
pub struct Viewer {
    offer: Offer,
    selected: SelectedRelease,
    trust: LocalTrust,
    binding: Binding,
    call: Call,
}

impl Viewer {
    pub fn token(&self) -> &CancelToken {
        self.call.cancel_token()
    }

    pub fn active(&self, index: &ManifestIndex, session: &Session, input: &Input) -> bool {
        !self.token().is_cancelled()
            && !self.call.worker().is_cancelled()
            && !self.call.deadline().is_expired()
            && self.offer.current(index, &self.selected, input)
            && session.is_enabled(self.offer.owner())
            && session.holds(index, self.offer.access, &self.binding)
            && trusted(&self.trust, &self.selected)
    }

    /// Additional limit for an independently authorized host reader. The
    /// application must also verify the exact source, purpose and read handle
    /// before I/O and before delivery. A range conveys no read authority.
    pub fn range(
        &self,
        index: &ManifestIndex,
        session: &Session,
        selected: &SelectedRelease,
        input: &Input,
        offset: u64,
        length: usize,
    ) -> Result<Range<u64>, ReadError> {
        if !self.selected.same_selection(selected) {
            return Err(ReadError::Changed);
        }
        if !self.active(index, session, input) {
            return Err(ReadError::Revoked);
        }
        input.bounds.select(offset, length)
    }

    /// Revalidate the new selection snapshot, grant and source lifetime
    /// immediately before the final, synchronous presentation effect.
    pub fn finish<T>(
        self,
        index: &ManifestIndex,
        session: &mut Session,
        selected: &SelectedRelease,
        input: &Input,
        effect: impl FnOnce() -> T,
    ) -> Result<T, ErrorCode> {
        if !self.selected.same_selection(selected) || !self.active(index, session, input) {
            session.cancel(&self.call);
            return Err(ErrorCode::StaleHandle);
        }
        session.execute(index, &self.call, input.scope, self.offer.access, effect)
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.token().cancel();
    }
}
