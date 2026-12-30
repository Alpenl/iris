//! Compiled inside catalog so that the runner and session list stay private.
use super::{Lease, PluginCenter};
use iris_app::resources::ReadError;
use iris_plugin_host::{
    Capability,
    catalog::viewers::{Input, Offer},
    grants::Scope,
    install::ReleaseVerifier,
    runner::{Pending, Ready, ViewerRequest, ViewerResult},
};
use std::time::{Instant, SystemTime};

const DENIED: &str = "本次文件授权或安装记录已失效。请返回来源重新选择。";
const FAILED: &str = "查看器未能打开此项。请检查所选格式和读取权限，或返回原列表。";

impl PluginCenter {
    /// A mounted input keeps this view across page turns. Reserve from the
    /// same sequence as other activations, without publishing any session.
    pub(in crate::ui::plugins) fn reserve_viewer(&mut self, profile: (u64, u64)) -> Option<u64> {
        self.scan_request(profile)?;
        self.next_view = self.next_view.checked_add(1)?;
        Some(self.next_view)
    }

    pub(in crate::ui::plugins) fn start_viewer<F>(
        &mut self,
        profile: (u64, u64),
        offer: &Offer,
        input: &Input,
        extension: Option<String>,
        locator: Option<String>,
        read: F,
    ) -> Result<(Lease, Pending), &'static str>
    where
        F: FnMut(u64, usize) -> Result<Vec<u8>, ReadError> + Send + 'static,
    {
        let installation = self.installation(profile, offer.owner()).ok_or(DENIED)?;
        if !matches!(input.scope(), Scope::Normal { profile: id, view, .. }
                if id == profile.0 && view != 0 && view <= self.next_view)
            || offer.capability() != Capability::ReadSelectedResource
            || offer.viewer().is_none()
            || !offer.current(&self.index, &installation.1, input)
            || self.inspect(|_, _| ()).is_none()
        {
            return Err(DENIED);
        }
        // A release can expire before the selected resource. Bound this
        // decision and the rendered result by the shorter lifetime.
        let (_, selected, trust) = &installation;
        let now = Instant::now();
        let lifetime = trust
            .verify(selected.id(), selected.version())
            .map_err(|_| DENIED)?
            .valid_until
            .duration_since(SystemTime::now())
            .map_err(|_| DENIED)?;
        let expires = now + lifetime.min(input.expires().saturating_duration_since(now));
        // Never reuse a previous page's grant, even for the same locator.
        let (lease, mut session) = Lease::issue(
            &self.index,
            offer.owner(),
            input.scope(),
            expires,
            [offer.access()],
        )?;
        let binding = session
            .bind(&self.index, offer.access())
            .map_err(|_| DENIED)?;
        let pending = self
            .runner
            .submit_viewer(
                &self.index,
                &mut session,
                installation,
                ViewerRequest {
                    offer,
                    input,
                    binding: &binding,
                    extension,
                    locator,
                    read,
                },
            )
            .map_err(|_| FAILED)?;
        self.edit(|_, sessions| sessions.push(session))
            .ok_or(DENIED)?;
        Ok((lease, pending))
    }

    pub(in crate::ui::plugins) fn finish_viewer(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        offer: &Offer,
        input: &Input,
        ready: Ready,
    ) -> Result<ViewerResult, &'static str> {
        let (_, selected, _) = self.installation(profile, &lease.owner).ok_or(DENIED)?;
        if offer.owner() != &lease.owner
            || lease.scope != input.scope()
            || !offer.current(&self.index, &selected, input)
        {
            return Err(DENIED);
        }
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(DENIED)?;
        ready
            .finish_viewer(&self.index, session, &selected, offer, input)
            .map_err(|_| FAILED)
    }

    /// Issue a capability-bound PDF lease for a verified, enabled, user-granted
    /// viewer plugin whose declared `ViewerSpec` matches PDF (`%PDF-`) and whose
    /// Wasm guest has just validated the selected resource. Never inspects plugin IDs.
    pub(in crate::ui::plugins) fn take_pdf_lease(
        &self,
        profile: (u64, u64),
        lease: &Lease,
        offer: &Offer,
    ) -> Result<crate::ui::PluginLease, &'static str> {
        let (_, selected, _) = self.installation(profile, &lease.owner).ok_or(DENIED)?;
        if offer.owner() != &lease.owner
            || offer.capability() != Capability::ReadSelectedResource
            || !offer
                .viewer()
                .is_some_and(|spec| spec.matches(None, b"%PDF-"))
        {
            return Err(DENIED);
        }
        let session = self
            .sessions
            .iter()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(DENIED)?;
        let binding = session
            .bind(&self.index, offer.access())
            .map_err(|_| DENIED)?;
        let plugin_lease = crate::ui::PluginLease {
            profile,
            owner: lease.owner.clone(),
            selected,
            session: lease.id.clone(),
            scope: lease.scope,
            access: offer.access(),
            binding,
            expires: lease.expires,
        };
        if !self.viewer_lease_current(&plugin_lease) {
            return Err(DENIED);
        }
        Ok(plugin_lease)
    }

    /// Live authority check for an active PDF document bound to a viewer plugin.
    /// Immediately returns `false` on disable, suspension, uninstall, permission
    /// revocation, version-trust revocation, or expiry.
    pub(in crate::ui) fn viewer_lease_current(&self, lease: &crate::ui::PluginLease) -> bool {
        if self.mode != iris_plugin_host::ProfileMode::Normal
            || Instant::now() >= lease.expires
            || !matches!(
                lease.scope,
                Scope::Normal {
                    profile,
                    window,
                    view,
                    ..
                } if profile == lease.profile.0 && window != 0 && view != 0
            )
        {
            return false;
        }
        let Some((_, selected, trust)) = self.installation(lease.profile, &lease.owner) else {
            return false;
        };
        if !selected.same_selection(&lease.selected)
            || !trust
                .verify(selected.id(), selected.version())
                .is_ok_and(|rel| {
                    rel.sha256 == selected.sha256() && &rel.source == selected.source()
                })
        {
            return false;
        }
        if !self.index.get(&lease.owner).is_some_and(|manifest| {
            iris_plugin_host::manifest::supports_viewer(manifest)
                && manifest
                    .viewer
                    .as_ref()
                    .is_some_and(|spec| spec.matches(None, b"%PDF-"))
        }) {
            return false;
        }
        self.sessions.iter().any(|session| {
            lease.session.belongs_to(session)
                && session.is_enabled(&lease.owner)
                && session.holds(&self.index, lease.access, &lease.binding)
        })
    }

    pub(in crate::ui) fn release_viewer_lease(&mut self, lease: &crate::ui::PluginLease) -> bool {
        self.release_activation(&lease.session)
    }
}
