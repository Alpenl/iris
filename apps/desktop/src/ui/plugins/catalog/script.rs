//! Host-owned submission, revalidation, and lifecycle control for verified
//! `entry: "plugin.js"` commands, interactive panels, and callbacks.
//!
//! Compiled inside `catalog` so `self.runner`, `self.index`, and `self.sessions`
//! remain encapsulated behind a single authorization boundary.
use super::{Lease, PluginCenter};
#[cfg(test)]
use iris_plugin_host::grants::Scope;
use iris_plugin_host::{
    Capability, ProfileMode,
    runner::{
        self, ErrorCode, ScriptCallbackRequest, ScriptCommandRequest, ScriptPanelRequest,
        ScriptPending, ScriptReady,
    },
    script::{
        CallbackId, EntryExport, Limits, ScriptEffects, ScriptPanelRender, ScriptRuntimeError,
        ScriptSessionToken,
    },
    session::Session,
};

fn is_script_command_primary(cap: Capability) -> bool {
    matches!(
        cap,
        Capability::Notifications
            | Capability::ReadState
            | Capability::Annotations
            | Capability::ControlPlayback
    )
}

fn is_script_panel_primary(cap: Capability) -> bool {
    matches!(
        cap,
        Capability::UiDockPanel
            | Capability::UiSidebar
            | Capability::UiModal
            | Capability::UiToolbar
    )
}

impl PluginCenter {
    /// Allocate a monotonically increasing non-zero window ID for per-window
    /// script state isolation (`MediaStateStore`) and `SemanticControlSet`.
    pub(in crate::ui) fn allocate_window_id(&mut self) -> u64 {
        self.next_window_id = self.next_window_id.saturating_add(1).max(1);
        self.next_window_id
    }

    /// Close all active script lanes and clear per-window temporary media state
    /// when a desktop window closes, leaving sibling windows unaffected.
    pub(in crate::ui) fn close_window(&mut self, window_id: u64) {
        if window_id != 0 {
            self.runner.close_window(window_id);
        }
    }

    /// Clear older load-generation media state when `window_id` opens or
    /// reopens media. Never called on seek of the same media load.
    pub(in crate::ui) fn advance_media_load(&mut self, window_id: u64, new_load_gen: u64) {
        if window_id != 0 && new_load_gen != 0 {
            self.runner.advance_media_load(window_id, new_load_gen);
        }
    }

    /// Immediately terminate a live script panel session and invalidate its
    /// callback token so late callbacks are rejected with zero side effects.
    pub(in crate::ui) fn close_script_session(&mut self, token: &ScriptSessionToken) {
        self.runner.close_script_session(token);
    }

    #[cfg(test)]
    pub(in crate::ui) fn media_state(&self) -> &iris_plugin_host::script::MediaStateStore {
        self.runner.media_state()
    }

    /// Return the currently live, user-granted capabilities for `lease`.
    /// Returns an empty vector if disabled, revoked, uninstalled, or untrusted.
    pub(in crate::ui::plugins) fn granted_capabilities(
        &self,
        profile: (u64, u64),
        lease: &Lease,
    ) -> Vec<Capability> {
        if self.mode != ProfileMode::Normal
            || self.installation(profile, &lease.owner).is_none()
            || self.inspect(|_, _| ()).is_none()
        {
            return Vec::new();
        }
        let Some(session) = self
            .sessions
            .iter()
            .find(|session| lease.matches(&self.index, session))
        else {
            return Vec::new();
        };
        lease
            .grants()
            .iter()
            .filter(|(access, binding)| session.holds(&self.index, *access, binding))
            .map(|(access, _)| access.capability())
            .collect()
    }

    /// Check whether `lease` still has a verified, enabled installation and live
    /// matching session in this center.
    pub(in crate::ui::plugins) fn lease_active(&self, profile: (u64, u64), lease: &Lease) -> bool {
        self.mode == ProfileMode::Normal
            && self.installation(profile, &lease.owner).is_some()
            && self.inspect(|index, sessions| {
                sessions.iter().any(|session| lease.matches(index, session))
            }) == Some(true)
    }

    pub(in crate::ui::plugins) fn submit_script_command(
        &mut self,
        lease: &Lease,
        session: &mut Session,
        installation: runner::Installation,
        command_id: &str,
        entry: Option<EntryExport>,
        limits: Limits,
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        if self.mode != ProfileMode::Normal || !lease.matches(&self.index, session) {
            return Err(ErrorCode::Denied.into());
        }
        let grants = lease
            .script_grants(is_script_command_primary)
            .ok_or(ErrorCode::Denied)?;
        self.runner.submit_script_command(
            &self.index,
            session,
            installation,
            ScriptCommandRequest {
                owner: &lease.owner,
                command_id,
                entry,
                scope: lease.scope,
                primary: grants.primary,
                extra_grants: &grants.extra,
                deadline: lease.expires,
                limits,
            },
        )
    }

    pub(in crate::ui::plugins) fn finish_script_command(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        ready: ScriptReady<ScriptEffects>,
    ) -> Result<ScriptEffects, ScriptRuntimeError> {
        let (_, current, _) = self
            .installation(profile, &lease.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(ErrorCode::StaleHandle)?;
        ready.finish(&self.index, session, &current, lease.scope)
    }

    pub(in crate::ui::plugins) fn submit_script_panel(
        &mut self,
        lease: &Lease,
        session: &mut Session,
        installation: runner::Installation,
        panel_id: &str,
        limits: Limits,
    ) -> Result<ScriptPending<ScriptPanelRender>, ScriptRuntimeError> {
        if self.mode != ProfileMode::Normal || !lease.matches(&self.index, session) {
            return Err(ErrorCode::Denied.into());
        }
        let grants = lease
            .script_grants(is_script_panel_primary)
            .ok_or(ErrorCode::Denied)?;
        self.runner.submit_script_panel(
            &self.index,
            session,
            installation,
            ScriptPanelRequest {
                owner: &lease.owner,
                panel_id,
                scope: lease.scope,
                primary: grants.primary,
                extra_grants: &grants.extra,
                deadline: lease.expires,
                limits,
            },
        )
    }

    pub(in crate::ui::plugins) fn finish_script_panel(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        ready: ScriptReady<ScriptPanelRender>,
    ) -> Result<ScriptPanelRender, ScriptRuntimeError> {
        let (_, current, _) = self
            .installation(profile, &lease.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(ErrorCode::StaleHandle)?;
        ready.finish(&self.index, session, &current, lease.scope)
    }

    /// Re-render an already-mounted script panel on its existing authorized
    /// session after a callback updates per-window media state.
    pub(in crate::ui::plugins) fn submit_script_panel_rerender(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        panel_id: &str,
        limits: Limits,
    ) -> Result<ScriptPending<ScriptPanelRender>, ScriptRuntimeError> {
        if self.mode != ProfileMode::Normal {
            return Err(ErrorCode::Denied.into());
        }
        let installation = self
            .installation(profile, &lease.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        let grants = lease
            .script_grants(is_script_panel_primary)
            .ok_or(ErrorCode::Denied)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(ErrorCode::StaleHandle)?;
        self.runner.submit_script_panel(
            &self.index,
            session,
            installation,
            ScriptPanelRequest {
                owner: &lease.owner,
                panel_id,
                scope: lease.scope,
                primary: grants.primary,
                extra_grants: &grants.extra,
                deadline: lease.expires,
                limits,
            },
        )
    }

    pub(in crate::ui::plugins) fn submit_script_callback(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        token: &ScriptSessionToken,
        callback_id: CallbackId,
        limits: Limits,
    ) -> Result<ScriptPending<ScriptEffects>, ScriptRuntimeError> {
        if self.mode != ProfileMode::Normal {
            return Err(ErrorCode::Denied.into());
        }
        let installation = self
            .installation(profile, &lease.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        let grants = lease
            .script_grants(is_script_panel_primary)
            .ok_or(ErrorCode::Denied)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(ErrorCode::StaleHandle)?;
        self.runner.submit_script_callback(
            &self.index,
            session,
            installation,
            ScriptCallbackRequest {
                owner: &lease.owner,
                token,
                callback_id,
                scope: lease.scope,
                primary: grants.primary,
                extra_grants: &grants.extra,
                deadline: lease.expires,
                limits,
            },
        )
    }

    pub(in crate::ui::plugins) fn finish_script_callback(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        ready: ScriptReady<ScriptEffects>,
    ) -> Result<ScriptEffects, ScriptRuntimeError> {
        let (_, current, _) = self
            .installation(profile, &lease.owner)
            .ok_or(ErrorCode::StaleHandle)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(ErrorCode::StaleHandle)?;
        ready.finish(&self.index, session, &current, lease.scope)
    }

    /// Issue a fresh activation lease for an explicit script command/panel call
    /// (used by both UI approval flows and integration tests).
    #[cfg(test)]
    pub(in crate::ui::plugins) fn issue_script_lease(
        &mut self,
        profile: (u64, u64),
        owner: &iris_plugin_host::manifest::Registration,
        scope: Scope,
        expires: std::time::Instant,
        capabilities: &[Capability],
    ) -> Result<Lease, &'static str> {
        let Scope::Normal { view, media, .. } = scope else {
            return Err("invalid scope");
        };
        if self.installation(profile, owner).is_none() {
            return Err("unverified installation");
        }
        let decisions = capabilities.iter().map(|&cap| {
            iris_plugin_host::grants::Access::local(
                cap,
                iris_plugin_host::grants::Requester::User,
                view,
                media,
            )
        });
        let (lease, session) = Lease::issue(&self.index, owner, scope, expires, decisions)?;
        self.edit(|_, sessions| sessions.push(session))
            .ok_or("restricted profile")?;
        Ok(lease)
    }
}
