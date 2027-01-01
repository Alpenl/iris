//! Host-side comparison of an explicit local selection. The installing UI
//! supplies a reviewed contribution, not a package name or a command string
//! from the guest. References, annotations and copies stay with the host.
mod album;
use crate::{
    Capability, HostSupport,
    grants::{Access, Binding, Requester, Scope},
    manifest::{ManifestIndex, Registration},
    session::{Call, Session},
};
pub use album::{Album, Candidate, Photo};
use iris_api::v2::ErrorCode;
pub use iris_core::annotations::{
    ColorLabel, Mark, PhotoColorFilter, PhotoFilter, PhotoRatingFilter,
};
use iris_core::library::{Entry, LocalFile, Location, MediaKey};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Folder {
    /// Live host generation. Media identity and content revision are
    /// independent of this transient session.
    pub scope: Scope,
    pub source: u64,
    pub revision: u64,
    pub left: MediaKey,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Use {
    Compare,
    Marks,
}

impl Folder {
    /// The source is the current authorized browser, not a path or an
    /// automatically expanded directory. No raw bytes are granted to a guest.
    pub fn access(self, purpose: Use) -> Access {
        Access::local(
            match purpose {
                Use::Compare => Capability::UiModal,
                Use::Marks => Capability::Annotations,
            },
            Requester::User,
            self.source,
            self.revision,
        )
    }

    fn valid(self) -> bool {
        self.source != 0
            && self.revision != 0
            && matches!(self.scope,Scope::Normal {profile, media,..}
                if profile != 0 && profile == self.left.profile.0
                    && media != 0 && self.left.content.0 != 0)
    }
}

impl Photo {
    pub fn local_file<'a>(&self, entry: &'a Entry) -> Option<&'a LocalFile> {
        match &entry.location {
            Location::Local(file)
                if entry.available && entry.key == self.media() && file.path == self.path() =>
            {
                Some(file)
            }
            _ => None,
        }
    }
}

/// Captured from the approved installation and the exact user decisions.
/// Matching metadata or re-granting the same access cannot revive a control.
#[derive(Clone)]
pub struct Contribution {
    owner: Registration,
    command: String,
    folder: Folder,
    display: Binding,
    marks: Option<Binding>,
}

impl Contribution {
    pub fn bind(
        index: &ManifestIndex,
        session: &Session,
        host: HostSupport<'_>,
        owner: &Registration,
        command: &str,
        folder: Folder,
    ) -> Result<Self, ErrorCode> {
        if !folder.valid() {
            return Err(ErrorCode::Denied);
        }
        index
            .resolve(owner, session, host)
            .map_err(|_| ErrorCode::Denied)?
            .command(command)
            .map_err(|_| ErrorCode::Unsupported)?;
        if !host.capabilities.contains(&Capability::UiModal) {
            return Err(ErrorCode::Unsupported);
        }
        let display = session.bind(index, folder.access(Use::Compare))?;
        let marks = if host.capabilities.contains(&Capability::Annotations) {
            session.bind(index, folder.access(Use::Marks)).ok()
        } else {
            None
        };
        Ok(Self {
            owner: owner.clone(),
            command: command.to_owned(),
            folder,
            display,
            marks,
        })
    }

    pub fn owner(&self) -> &Registration {
        &self.owner
    }

    pub fn command(&self) -> &str {
        &self.command
    }
    pub fn folder(&self) -> Folder {
        self.folder
    }

    pub fn marks_expiry(&self) -> Option<std::time::Instant> {
        self.marks.as_ref().map(|b| b.expires().instant())
    }

    fn binding(&self, purpose: Use) -> Option<&Binding> {
        match purpose {
            Use::Compare => Some(&self.display),
            Use::Marks => self.marks.as_ref(),
        }
    }

    fn authorizes(&self, index: &ManifestIndex, session: &Session, purpose: Use) -> bool {
        self.binding(purpose)
            .is_some_and(|grant| session.holds(index, self.folder.access(purpose), grant))
    }

    fn matches(&self, index: &ManifestIndex, session: &Session, purpose: Use) -> bool {
        session.is_enabled(&self.owner)
            && self.authorizes(index, session, Use::Compare)
            && (purpose == Use::Compare || self.authorizes(index, session, purpose))
    }

    /// Presentation only. Session::begin checks the live window and view.
    pub fn available(
        &self,
        index: &ManifestIndex,
        sessions: &[Session],
        folder: Folder,
        purpose: Use,
    ) -> bool {
        self.folder == folder && sessions.iter().any(|s| self.matches(index, s, purpose))
    }

    /// Execute a host action and retain a separately cancellable operation
    /// during its asynchronous part. Executed calls alone are no longer
    /// pending and therefore would not observe a later per-capability revoke.
    pub fn start(
        &self,
        index: &ManifestIndex,
        sessions: &mut [Session],
        folder: Folder,
        purpose: Use,
    ) -> Result<Permit, ErrorCode> {
        if folder != self.folder {
            return Err(ErrorCode::StaleHandle);
        }
        let session = sessions
            .iter_mut()
            .find(|s| self.matches(index, s, purpose))
            .ok_or(ErrorCode::Denied)?;
        let grant = self.binding(purpose).ok_or(ErrorCode::Denied)?;
        let actual = folder.access(purpose);
        let expires = grant.expires().min(self.display.expires()).instant();
        let mut pending = Permit {
            action: session.begin(index, grant, folder.scope, actual, expires)?,
            display: None,
        };
        let cancel_pending = |session: &mut Session, pending: &Permit| {
            session.cancel(&pending.action);
            if let Some(display) = &pending.display {
                session.cancel(display);
            }
        };
        if purpose == Use::Marks {
            // A surviving annotations grant must not outlive the view that
            // identified the selected photos. Propagate cancellation into
            // the worker even before the next desktop observation.
            let view = match session.begin(
                index,
                &self.display,
                folder.scope,
                folder.access(Use::Compare),
                expires,
            ) {
                Ok(call) => pending.display.insert(call),
                Err(err) => {
                    cancel_pending(session, &pending);
                    return Err(err);
                }
            };
            if view
                .cancel_token()
                .link(pending.action.cancel_token())
                .is_err()
            {
                cancel_pending(session, &pending);
                return Err(ErrorCode::Cancelled);
            }
        }
        let action = match session.begin(index, grant, folder.scope, actual, expires) {
            Ok(call) => call,
            Err(err) => {
                cancel_pending(session, &pending);
                return Err(err);
            }
        };
        session.execute(index, &action, folder.scope, actual, || pending)
    }
}

/// Keep the compare permit for the panel lifetime. Mark and filtered copy
/// jobs additionally require their own annotations permit.
pub struct Permit {
    action: Call,
    display: Option<Call>,
}

impl Permit {
    pub fn active(&self) -> bool {
        self.action.is_live()
    }

    pub fn cancel(&self) {
        self.action.cancel_token().cancel();
        if let Some(display) = &self.display {
            display.cancel_token().cancel();
        }
    }

    pub fn token(&self) -> &iris_base::rt::CancelToken {
        self.action.cancel_token()
    }

    pub fn expires(&self) -> std::time::Instant {
        self.action.deadline().instant()
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests;
