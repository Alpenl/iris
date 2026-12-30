//! Host-owned decisions. Identities below are handles resolved by the app, never
//! requester fields, paths, or permission booleans deserialized from a plugin.

use iris_api::v2::Capability;
use iris_base::rt::Deadline;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Normal {
        profile: u64,
        window: u64,
        view: u64,
        media: u64,
    },
    // No isolated temporary extension runtime is available in these modes.
    Private,
    Safe,
}

impl Scope {
    pub const fn normal(profile: u64, window: u64, view: u64, media: u64) -> Self {
        Self::Normal {
            profile,
            window,
            view,
            media,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Requester {
    User,
    Workflow(u64),
    Ai(u64),
    Plugin(u64),
    External { connection: u64, tool: u64 },
    Page,
    Test,
}

/// The resource and its revision identify the specific approved operation or
/// preview, including any cost. A source account does not identify the caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub(crate) capability: Capability,
    pub(crate) requester: Requester,
    resource: u64,
    revision: u64,
    source: Option<(u64, u64)>,
    delivery: Option<(u64, u64)>,
}

impl Access {
    pub fn local(
        capability: Capability,
        requester: Requester,
        resource: u64,
        revision: u64,
    ) -> Self {
        Self {
            capability,
            requester,
            resource,
            revision,
            source: None,
            delivery: None,
        }
    }

    #[must_use]
    pub fn with_source(mut self, installation: u64, account: u64) -> Self {
        self.source = Some((installation, account));
        self
    }

    /// Bind the exact reviewed destination (including endpoint and account)
    /// and byte count. Transport must still enforce the declared network policy.
    #[must_use]
    pub fn to_recipient(mut self, recipient: u64, bytes: u64) -> Self {
        self.delivery = Some((recipient, bytes));
        self
    }

    pub const fn capability(self) -> Capability {
        self.capability
    }

    pub const fn requester(self) -> Requester {
        self.requester
    }

    pub const fn resource(self) -> u64 {
        self.resource
    }

    pub const fn revision(self) -> u64 {
        self.revision
    }

    pub const fn source(self) -> Option<(u64, u64)> {
        self.source
    }

    pub const fn delivery(self) -> Option<(u64, u64)> {
        self.delivery
    }

    pub const fn is_outbound(self) -> bool {
        matches!(
            self.capability,
            Capability::NetHttp
                | Capability::NetTcp
                | Capability::NetWs
                | Capability::UploadSelection
                | Capability::SubtitleTranslate
        )
    }

    pub(crate) fn outbound(self) -> bool {
        self.is_outbound()
    }

    pub(crate) fn can_grant(self) -> bool {
        !matches!(self.requester, Requester::Page | Requester::Test)
            && self.outbound() == self.delivery.is_some()
            && (self.capability != Capability::ReadSelectedResource
                || (self.requester == Requester::User
                    && self.source.is_some()
                    && self.resource != 0))
    }
}

/// A rendered action retains the identity of the decision it saw. Reissuing
/// the exact same decision allocates a different identity, even in one view.
#[derive(Clone)]
pub struct Binding(Arc<Grant>);

struct Grant {
    access: Access,
    expires: Deadline,
    viewer_used: AtomicBool,
}

impl Binding {
    pub(crate) fn new(access: Access, expires: Deadline) -> Self {
        Self(Arc::new(Grant {
            access,
            expires,
            viewer_used: AtomicBool::new(false),
        }))
    }

    /// A cancelled, failed or abandoned viewer request cannot be replayed via
    /// a cloned binding. Another user action must issue a new decision.
    pub(crate) fn claim_viewer(&self) -> bool {
        self.0.access.capability == Capability::ReadSelectedResource
            && !self.0.viewer_used.swap(true, Ordering::AcqRel)
    }

    pub(crate) fn access(&self) -> Access {
        self.0.access
    }

    pub(crate) fn expires(&self) -> Deadline {
        self.0.expires
    }

    pub(crate) fn same_grant(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
