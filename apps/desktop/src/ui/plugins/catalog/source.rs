//! An installed source is enabled in one window. Its script runs with only a
//! metadata grant. A separate session owns the reviewed HTTP connection.
use super::{PluginCenter, Registration, Session};
use iris_base::{fs_util::new_file::checkpoint_digest, rt::CancelToken, text::has_control_or_bidi};
use iris_plugin_host::{
    Capability,
    grants::{Access, Binding, Requester, Scope},
    install::{ReleaseVerifier, SelectedRelease},
    runner::{ScriptPending, ScriptReady, ScriptSourceRequest},
    session::SessionId,
    webdav::{Error, SourceInput, SourceOutput, declares_provider},
};
use std::{
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

#[derive(Clone)]
pub(in crate::ui) struct SourceOffer {
    owner: Registration,
    selected: SelectedRelease,
    command_id: String,
    pub command_title: String,
    pub label: String,
    pub supports_login: bool,
}

pub(in crate::ui) struct SourceLifetime(pub CancelToken);

impl Drop for SourceLifetime {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Clone)]
pub(in crate::ui) struct SourceSessions {
    local: SessionId,
    transport: SessionId,
}

pub(in crate::ui) struct SourceLease {
    pub offer: SourceOffer,
    pub sessions: SourceSessions,
    pub expires: Instant,
    pub lifetime: Arc<SourceLifetime>,
    pub installation: u64,
    profile: (u64, u64),
    scope: Scope,
    grant: Option<(Access, Binding)>,
}

impl SourceLease {
    pub fn approved(&self, endpoint: u64, account: u64) -> Option<u64> {
        let (access, _) = self.grant.as_ref()?;
        (access.resource() == endpoint
            && access.source() == Some((self.installation, account))
            && !self.lifetime.0.is_cancelled()
            && Instant::now() < self.expires)
            .then_some(self.profile.0)
    }

    pub fn matches_window(&self, profile: Option<(u64, u64)>, window: u64) -> bool {
        profile == Some(self.profile)
            && matches!(self.scope, Scope::Normal { window: active, .. } if window == active)
            && !self.lifetime.0.is_cancelled()
            && Instant::now() < self.expires
    }
}

impl PluginCenter {
    pub(in crate::ui) fn source_offers(&self, profile: (u64, u64)) -> Vec<SourceOffer> {
        self.index
            .declarations()
            .filter_map(|(owner, manifest)| {
                let descriptor = manifest.source_provider.as_ref()?;
                if !declares_provider(manifest) || has_control_or_bidi(&descriptor.label) {
                    return None;
                }
                let command = manifest
                    .commands
                    .iter()
                    .find(|c| c.id == descriptor.add_command_id)?;
                let command_title = super::sanitize_label(Some(&command.title), 48)?;
                let (_, selected, _) = self.installation(profile, owner)?;
                Some(SourceOffer {
                    owner: owner.clone(),
                    command_id: command.id.clone(),
                    command_title,
                    label: format!(
                        "{} · {} {}",
                        descriptor.label,
                        selected.id(),
                        selected.version()
                    ),
                    selected,
                    supports_login: manifest.permissions.contains(&Capability::Secrets),
                })
            })
            .collect()
    }

    pub(in crate::ui) fn enable_source(
        &mut self,
        profile: (u64, u64),
        window: u64,
        offer: &SourceOffer,
    ) -> Result<SourceLease, Error> {
        let (_, selected, trust) = self
            .installation(profile, &offer.owner)
            .ok_or(Error::Denied)?;
        if [profile.0, profile.1, window].contains(&0)
            || !selected.same_selection(&offer.selected)
            || !self.index.get(&offer.owner).is_some_and(declares_provider)
        {
            return Err(Error::Denied);
        }
        let release = trust
            .verify(selected.id(), selected.version())
            .map_err(|_| Error::Denied)?;
        let lifetime = release
            .valid_until
            .duration_since(SystemTime::now())
            .map_err(|_| Error::Cancelled)?;
        let expires = Instant::now() + lifetime.min(Duration::from_secs(1800));
        let view = self.next_view.checked_add(1).ok_or(Error::Limit)?;
        let scope = Scope::normal(profile.0, window, view, 0);
        let local = Session::enabled(offer.owner.clone(), scope);
        let transport = Session::enabled(offer.owner.clone(), scope);
        let sessions = SourceSessions {
            local: local.identity(),
            transport: transport.identity(),
        };
        let digest = checkpoint_digest(&[
            b"iris/source-installation/v1",
            &profile.0.to_le_bytes(),
            selected.id().as_bytes(),
            selected.source().publisher.as_bytes(),
            selected.source().repository.as_bytes(),
            &selected.sha256(),
        ]);
        let installation =
            u64::from_le_bytes(digest[..8].try_into().expect("digest prefix")).max(1);
        self.edit(|_, all| all.extend([local, transport]))
            .ok_or(Error::Denied)?;
        self.next_view = view;
        Ok(SourceLease {
            offer: offer.clone(),
            profile,
            scope,
            sessions,
            expires,
            lifetime: Arc::new(SourceLifetime(CancelToken::new())),
            installation,
            grant: None,
        })
    }

    pub(in crate::ui) fn source_current(&self, lease: &SourceLease) -> bool {
        !lease.lifetime.0.is_cancelled()
            && Instant::now() < lease.expires
            && self
                .installation(lease.profile, &lease.offer.owner)
                .is_some_and(|(_, selected, _)| selected.same_selection(&lease.offer.selected))
            && [&lease.sessions.local, &lease.sessions.transport]
                .iter()
                .all(|id| {
                    self.sessions
                        .iter()
                        .any(|s| id.belongs_to(s) && s.is_enabled(&lease.offer.owner))
                })
    }

    pub(in crate::ui) fn release_source(&mut self, ids: &SourceSessions) {
        self.edit(|_, sessions| {
            sessions.retain(|s| !ids.local.belongs_to(s) && !ids.transport.belongs_to(s))
        });
    }

    pub(in crate::ui) fn authorize_source(
        &mut self,
        lease: &mut SourceLease,
        endpoint: u64,
        account: u64,
    ) -> Result<ScriptPending<SourceOutput>, Error> {
        if !self.source_current(lease)
            || endpoint == 0
            || lease.grant.is_some()
            || (account != 0 && !lease.offer.supports_login)
        {
            return Err(Error::Denied);
        }
        let Scope::Normal { view, .. } = lease.scope else {
            return Err(Error::Denied);
        };
        let access = |cap| {
            Access::local(cap, Requester::User, endpoint, view)
                .with_source(lease.installation, account)
        };
        let media = access(Capability::MediaSource);
        // These calls live exactly as long as the connection, including when
        // ownership moves to a gallery or player. Revoking any one interrupts
        // pending socket reads immediately. The guest never holds an outbound grant.
        let grant = self
            .edit(|index, sessions| {
                let mut begin = |id: &SessionId, operation: Access| {
                    let session = sessions
                        .iter_mut()
                        .find(|s| id.belongs_to(s))
                        .ok_or(Error::Denied)?;
                    session
                        .grant(index, Requester::User, operation, lease.expires)
                        .map_err(|_| Error::Denied)?;
                    let binding = session.bind(index, operation).map_err(|_| Error::Denied)?;
                    let call = session
                        .begin(index, &binding, lease.scope, operation, lease.expires)
                        .map_err(|_| Error::Denied)?;
                    call.cancel_token()
                        .link(&lease.lifetime.0)
                        .map_err(|_| Error::Cancelled)?;
                    Ok::<_, Error>(binding)
                };
                // No user payload is uploaded. The HTTP implementation emits
                // only a fixed metadata request to the approved collection.
                begin(
                    &lease.sessions.transport,
                    access(Capability::NetHttp).to_recipient(endpoint, 0),
                )?;
                if account != 0 {
                    begin(&lease.sessions.local, access(Capability::Secrets))?;
                }
                begin(&lease.sessions.local, media)
            })
            .ok_or(Error::Denied)??;
        lease.grant = Some((media, grant));
        self.submit_source(lease, SourceInput::Request)
    }

    pub(in crate::ui) fn submit_source(
        &mut self,
        lease: &SourceLease,
        input: SourceInput,
    ) -> Result<ScriptPending<SourceOutput>, Error> {
        if !self.source_current(lease) {
            return Err(Error::Cancelled);
        }
        let (access, binding) = lease.grant.as_ref().ok_or(Error::Denied)?;
        let installation = self
            .installation(lease.profile, &lease.offer.owner)
            .ok_or(Error::Denied)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.sessions.local.belongs_to(s))
            .ok_or(Error::Denied)?;
        let pending = self
            .runner
            .submit_script_source(
                &self.index,
                session,
                installation,
                ScriptSourceRequest {
                    owner: &lease.offer.owner,
                    command_id: &lease.offer.command_id,
                    scope: lease.scope,
                    primary: (*access, binding),
                    deadline: lease.expires,
                    input,
                },
            )
            .map_err(|_| Error::Denied)?;
        lease
            .lifetime
            .0
            .link(&pending.cancel_token())
            .map_err(|_| Error::Cancelled)?;
        Ok(pending)
    }

    pub(in crate::ui) fn finish_source(
        &mut self,
        lease: &SourceLease,
        ready: ScriptReady<SourceOutput>,
    ) -> Result<SourceOutput, Error> {
        if !self.source_current(lease) {
            return Err(Error::Cancelled);
        }
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.sessions.local.belongs_to(s))
            .ok_or(Error::Denied)?;
        ready
            .finish(&self.index, session, &lease.offer.selected, lease.scope)
            .map_err(|_| Error::Cancelled)
    }
}
