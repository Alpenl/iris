//! Only the reviewed command can request its matching host-owned panel.
//! The command carries no state snapshot or access to local works.
use super::{
    Access, Binding, Capability, Lease, ManifestIndex, PluginCenter, Scope, Session, declared,
    runner,
};
use crate::ui::study;
use iris_app::resume::Target;

const DENIED: &str = "学习面板命令未获授权，或当前媒体已经改变。";

impl Lease {
    pub(in crate::ui::plugins) fn panel_mode(
        scope: Scope,
        target: Target,
    ) -> Option<(runner::Mode, Access)> {
        let Scope::Normal { media, .. } = scope else {
            return None;
        };
        let access = study::access(scope, target, Capability::UiDockPanel)?;
        let mode = runner::Mode::DockPanel {
            media,
            revision: target.media.revision.0,
        };
        runner::Runner::supports(mode, access).then_some((mode, access))
    }

    pub(super) fn learning(
        &self,
        index: &ManifestIndex,
        target: Target,
        command: &str,
    ) -> Option<(runner::Mode, Access, &Binding)> {
        let (mode, access) = Self::panel_mode(self.scope, target)?;
        let offer = declared(index, &self.owner)
            .into_iter()
            .find(|o| o.panel_command && o.command == command)?;
        // Match every permission to this media revision, including extras.
        // A valid dock grant alone cannot authorize playback or a note view.
        let granted = |cap| {
            study::access(self.scope, target, cap)
                .is_some_and(|expected| self.grants.iter().any(|(a, _)| *a == expected))
        };
        if !offer.required.iter().copied().all(granted) {
            return None;
        }
        let optional: Vec<_> = offer
            .optional
            .iter()
            .copied()
            .filter(|&cap| granted(cap))
            .collect();
        if offer.required.len() + optional.len() != self.grants.len()
            || !offer.allows_additional(&optional)
        {
            return None;
        }
        let (_, binding) = self.grants.iter().find(|(a, _)| *a == access)?;
        Some((mode, access, binding))
    }
}

pub(super) fn requested(command: &str, commands: &[runner::HostCommand]) -> bool {
    matches!(commands, [runner::HostCommand::OpenDockPanel { panel_id }] if panel_id == command)
}

impl PluginCenter {
    pub(in crate::ui::plugins) fn submit_learning(
        &mut self,
        lease: &Lease,
        session: &mut Session,
        installation: runner::Installation,
        target: Target,
        command: &str,
    ) -> Result<runner::Pending, &'static str> {
        let (_, selected, _) = self
            .installation((target.media.profile.0, target.session), &lease.owner)
            .ok_or(DENIED)?;
        if !installation.1.same_selection(&selected) || !lease.matches(&self.index, session) {
            return Err(DENIED);
        }
        let (mode, access, binding) = lease.learning(&self.index, target, command).ok_or(DENIED)?;
        self.runner
            .submit(
                &self.index,
                session,
                installation,
                runner::Command {
                    owner: &lease.owner,
                    id: command,
                    binding,
                    scope: lease.scope,
                    access,
                    deadline: lease.expires,
                    mode,
                },
            )
            .map_err(|_| "未能启动面板命令，请检查安装记录和授权。")
    }

    pub(in crate::ui::plugins) fn finish_learning(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        target: Target,
        command: &str,
        ready: runner::Ready,
    ) -> Result<(), &'static str> {
        if profile != (target.media.profile.0, target.session) {
            return Err(DENIED);
        }
        let (_, current, _) = self.installation(profile, &lease.owner).ok_or(DENIED)?;
        let (_, access, _) = lease.learning(&self.index, target, command).ok_or(DENIED)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(DENIED)?;
        ready
            .finish(
                &self.index,
                session,
                &current,
                lease.scope,
                access,
                |commands| requested(command, commands).then_some(()).ok_or(DENIED),
            )
            .map_err(|_| DENIED)?
    }
}
