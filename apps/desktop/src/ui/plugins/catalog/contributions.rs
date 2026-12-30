//! Static declarations suggest review choices. They cannot establish
//! whether this host implements a particular operation.
use super::{
    Capability, ManifestIndex, PluginCenter, ProfileMode, Registration, Session, Snapshot,
};
use crate::ui::semantic_control::{
    ControlSource, SemanticControlDescriptor, validate_semantic_control,
};
use iris_plugin_host::{
    HostSupport, PackageEntry,
    culling::{Contribution, Folder, Use},
    grants::{Access, Binding, Requester, Scope},
    highlights::COMMANDS,
    runner::{self, PHOTO_COMPARE},
    session::SessionId,
};
use std::time::Instant;

mod panel;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::plugins) enum Purpose {
    Notifications,
    Compare,
    Highlights,
    Study,
    Minutes,
    ScriptCommand,
    ScriptPanel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui::plugins) struct Offer {
    pub command: String,
    pub purpose: Purpose,
    pub required: Vec<Capability>,
    pub optional: Vec<Capability>,
    pub panel_command: bool,
}

impl Offer {
    pub fn supported(&self, host: HostSupport<'_>, additional: &[Capability]) -> bool {
        let runtime_ok = matches!(
            self.purpose,
            Purpose::Minutes | Purpose::ScriptCommand | Purpose::ScriptPanel
        ) || host.wasm;
        runtime_ok
            && (!matches!(self.purpose, Purpose::Study | Purpose::Highlights) || self.panel_command)
            && (self.purpose != Purpose::Compare || self.command == PHOTO_COMPARE)
            && self
                .required
                .iter()
                .chain(additional)
                .all(|c| host.capabilities.contains(c))
            && self.allows_additional(additional)
    }

    fn allows_additional(&self, additional: &[Capability]) -> bool {
        additional.iter().all(|c| self.optional.contains(c))
            && (!additional.contains(&Capability::ReadMediaAudio)
                || self.required.contains(&Capability::ReadState)
                || additional.contains(&Capability::ReadState))
    }
}

fn declared(index: &ManifestIndex, owner: &Registration) -> Vec<Offer> {
    use Capability::*;
    let mut offers = Vec::new();
    let Some(manifest) = index.get(owner).filter(|m| m.entry.is_some()) else {
        return offers;
    };
    let has = |cap: &Capability| manifest.permissions.contains(cap);

    if PackageEntry::from_manifest(manifest) == Ok(PackageEntry::Script) {
        let script_extras: Vec<Capability> =
            [ReadState, Notifications, Annotations, ControlPlayback]
                .into_iter()
                .filter(has)
                .collect();
        for item in &manifest.commands {
            let descriptor = SemanticControlDescriptor::new(
                item.id.as_str(),
                item.title.as_str(),
                ControlSource::Scripted,
                None,
            );
            if validate_semantic_control(&descriptor).is_err()
                || !runner::declares_script_command(manifest, &item.id)
                || script_extras.is_empty()
            {
                continue;
            }
            offers.push(Offer {
                command: item.id.clone(),
                purpose: Purpose::ScriptCommand,
                required: script_extras.clone(),
                optional: Vec::new(),
                panel_command: false,
            });
        }
        let mut added_panel = false;
        if has(&UiDockPanel) && manifest.subscribe_events.iter().any(|e| e == "dock_panel") {
            for panel in &manifest.dock_panels {
                let descriptor = SemanticControlDescriptor::new(
                    panel.id.as_str(),
                    panel.title.as_str(),
                    ControlSource::Scripted,
                    Some(UiDockPanel),
                );
                if validate_semantic_control(&descriptor).is_err()
                    || !runner::declares_script_panel(manifest, &panel.id)
                {
                    continue;
                }
                let mut required = vec![UiDockPanel];
                for &cap in &script_extras {
                    if !required.contains(&cap) {
                        required.push(cap);
                    }
                }
                offers.push(Offer {
                    command: panel.id.clone(),
                    purpose: Purpose::ScriptPanel,
                    required,
                    optional: Vec::new(),
                    panel_command: true,
                });
                added_panel = true;
            }
        }
        if !added_panel && let Some(surface) = [UiSidebar, UiToolbar, UiModal].into_iter().find(has)
        {
            let panel_id = manifest.id.as_str();
            let descriptor = SemanticControlDescriptor::new(
                panel_id,
                manifest.name.as_str(),
                ControlSource::Scripted,
                Some(surface),
            );
            if validate_semantic_control(&descriptor).is_ok()
                && runner::declares_script_panel(manifest, panel_id)
            {
                let mut required = vec![surface];
                for &cap in &script_extras {
                    if !required.contains(&cap) {
                        required.push(cap);
                    }
                }
                offers.push(Offer {
                    command: panel_id.to_owned(),
                    purpose: Purpose::ScriptPanel,
                    required,
                    optional: Vec::new(),
                    panel_command: true,
                });
            }
        }
        return offers;
    }

    let mut add = |command: &str, purpose, required: &[Capability], optional: &[Capability]| {
        if required.iter().all(has) {
            // Keep old declarations visible for review. Neither a bare
            // command nor a panel-only example can launch the native editor.
            let panel_command = matches!(purpose, Purpose::Study | Purpose::Highlights)
                && runner::declares_panel(manifest, command);
            let mut required = required.to_vec();
            if purpose == Purpose::Highlights {
                required.insert(0, UiDockPanel);
            }
            offers.push(Offer {
                command: command.to_owned(),
                purpose,
                panel_command,
                optional: optional
                    .iter()
                    .copied()
                    .filter(has)
                    .filter(|cap| !required.contains(cap))
                    .collect(),
                required,
            });
        }
    };

    for item in &manifest.commands {
        let descriptor = SemanticControlDescriptor::new(
            item.id.as_str(),
            item.title.as_str(),
            ControlSource::Scripted,
            None,
        );
        if validate_semantic_control(&descriptor).is_err() {
            continue;
        }
        add(&item.id, Purpose::Notifications, &[Notifications], &[]);
        if COMMANDS.contains(&item.id.as_str()) {
            let primary = if item.id == "note_highlight" {
                ReadState
            } else {
                ControlPlayback
            };
            let extra = if has(&ReadState) && has(&ReadMediaAudio) {
                &[ReadState, ReadMediaAudio][..]
            } else {
                &[][..]
            };
            add(&item.id, Purpose::Highlights, &[primary], extra);
        }
        if item.id == PHOTO_COMPARE
            && manifest.entry.as_deref() == Some("plugin.wasm")
            && manifest.settings_command_id.as_deref() != Some(PHOTO_COMPARE)
        {
            add(&item.id, Purpose::Compare, &[UiModal], &[Annotations]);
        }
    }
    for panel in &manifest.dock_panels {
        // Neither a highlight nor an unrelated dock panel is a notes editor.
        if panel.id != "study" {
            continue;
        }
        let descriptor = SemanticControlDescriptor::new(
            panel.id.as_str(),
            panel.title.as_str(),
            ControlSource::Scripted,
            Some(UiDockPanel),
        );
        if validate_semantic_control(&descriptor).is_err() {
            continue;
        }
        add(
            &panel.id,
            Purpose::Study,
            &[UiDockPanel, ReadState],
            &[ReadSubtitleCue, InsertVideoFrame, TranscribeAudio],
        );
    }
    // The destination is the public built-in notes contract. The sender is
    // not restricted to a specific publisher or package.
    if manifest.dependencies.iter().any(|dep| {
        dep.id == "iris.notes"
            && dep.github_spec.is_none()
            && dep
                .contract
                .as_ref()
                .is_some_and(|c| c.id == "notes.append" && c.version == 1)
    }) && let Some(cap) = [UiSidebar, UiDockPanel, UiModal, UiToolbar]
        .into_iter()
        .find(has)
    {
        add("", Purpose::Minutes, &[cap], &[]);
    }
    offers
}

#[derive(Clone)]
pub(in crate::ui::plugins) struct Lease {
    pub owner: Registration,
    pub scope: Scope,
    pub expires: Instant,
    pub id: SessionId,
    grants: Vec<(Access, Binding)>,
}

pub(in crate::ui::plugins) struct ScriptGrants<'a> {
    pub primary: (Access, &'a Binding),
    pub extra: Vec<(Access, Binding)>,
}

impl Lease {
    pub fn issue(
        index: &ManifestIndex,
        owner: &Registration,
        scope: Scope,
        expires: Instant,
        decisions: impl IntoIterator<Item = Access>,
    ) -> Result<(Self, Session), &'static str> {
        const DENIED: &str = "无法为当前操作授权，请重新核对权限。";
        if !matches!(scope, Scope::Normal { profile,window,view,.. } if profile!=0 && window!=0 && view!=0)
            || index.get(owner).is_none_or(|m| m.entry.is_none())
        {
            return Err(DENIED);
        }
        let mut session = Session::enabled(owner.clone(), scope);
        let mut grants = Vec::new();
        for access in decisions {
            session
                .grant(index, Requester::User, access, expires)
                .map_err(|_| DENIED)?;
            let binding = session.bind(index, access).map_err(|_| DENIED)?;
            grants.push((access, binding));
        }

        let lease = Self {
            owner: owner.clone(),
            scope,
            expires,
            id: session.identity(),
            grants,
        };
        if lease.grants.is_empty() || !lease.matches(index, &session) {
            return Err(DENIED);
        }
        Ok((lease, session))
    }

    pub fn matches(&self, index: &ManifestIndex, session: &Session) -> bool {
        self.id.belongs_to(session)
            && session.is_enabled(&self.owner)
            && self
                .grants
                .iter()
                .all(|(access, binding)| session.holds(index, *access, binding))
    }

    pub fn grants(&self) -> &[(Access, Binding)] {
        &self.grants
    }

    pub fn script_grants(&self, allow_primary: fn(Capability) -> bool) -> Option<ScriptGrants<'_>> {
        let primary_idx = self
            .grants
            .iter()
            .position(|(access, _)| allow_primary(access.capability()))?;
        let primary = (self.grants[primary_idx].0, &self.grants[primary_idx].1);
        let extra = self
            .grants
            .iter()
            .enumerate()
            .filter(|&(idx, _)| idx != primary_idx)
            .map(|(_, pair)| pair.clone())
            .collect();
        Some(ScriptGrants { primary, extra })
    }

    pub fn notification(&self) -> Option<(Access, &Binding)> {
        let [(access, binding)] = self.grants.as_slice() else {
            return None;
        };
        let Scope::Normal { view, .. } = self.scope else {
            return None;
        };
        (*access == Access::local(Capability::Notifications, Requester::User, view, 0))
            .then_some((*access, binding))
    }

    fn comparison(&self, folder: Folder) -> Option<(Access, &Binding)> {
        if self.scope != folder.scope {
            return None;
        }
        let (display, remaining) = self.grants.split_first()?;
        if display.0 != folder.access(Use::Compare)
            || !(remaining.is_empty()
                || matches!(remaining, [(access, _)] if *access == folder.access(Use::Marks)))
        {
            return None;
        }
        Some((display.0, &display.1))
    }
}

impl PluginCenter {
    pub(super) fn offers(&self, snapshot: &Snapshot) -> Vec<Offer> {
        if self.mode != ProfileMode::Normal
            || snapshot.mode != ProfileMode::Normal
            || snapshot.directory.is_some()
            || self.is_example_center()
        {
            return Vec::new();
        }
        let Some(owner) = snapshot
            .current()
            .and_then(|item| item.owner.registration())
        else {
            return Vec::new();
        };
        if !self.installed.registered(owner) || !self.installed.authorized(owner) {
            return Vec::new();
        }
        declared(&self.index, owner)
    }

    pub(in crate::ui::plugins) fn next_activation(
        &self,
        snapshot: &Snapshot,
        profile: (u64, u64),
        offer: &Offer,
    ) -> Option<u64> {
        if profile.0 == 0
            || profile.1 == 0
            || self.installed.scope() != Some(profile)
            || !self.current(ProfileMode::Normal, snapshot)
            || !self.offers(snapshot).contains(offer)
        {
            return None;
        }
        self.next_view.checked_add(1)
    }

    pub(in crate::ui::plugins) fn publish_activation(
        &mut self,
        view: u64,
        lease: &Lease,
        session: Session,
    ) -> Result<(), &'static str> {
        const CHANGED: &str = "窗口或授权已改变，请重新选择。";
        if self.next_view.checked_add(1) != Some(view)
            || !matches!(lease.scope, Scope::Normal {profile,view:mounted,..}
                if mounted==view && self.installed.scope().is_some_and(|scope|scope.0==profile))
            || !lease.matches(&self.index, &session)
            || !self.installed.registered(&lease.owner)
            || !self.installed.authorized(&lease.owner)
        {
            return Err(CHANGED);
        }
        self.edit(|_, sessions| sessions.push(session))
            .ok_or(CHANGED)?;
        self.next_view = view;
        Ok(())
    }

    pub(in crate::ui::plugins) fn release_activation(&mut self, id: &SessionId) -> bool {
        if !self.sessions.iter().any(|s| id.belongs_to(s)) {
            return false;
        }
        self.edit(|_, sessions| sessions.retain(|s| !id.belongs_to(s)))
            .is_some()
    }
}

impl PluginCenter {
    pub(in crate::ui::plugins) fn submit_comparison(
        &mut self,
        lease: &Lease,
        session: &mut Session,
        installation: runner::Installation,
        entry: &Contribution,
    ) -> Result<runner::Pending, &'static str> {
        const DENIED: &str = "未能核实本次照片比较授权。";
        let folder = entry.folder();
        let (access, binding) = lease.comparison(folder).ok_or(DENIED)?;
        if entry.command() != PHOTO_COMPARE
            || entry.owner() != &lease.owner
            || !lease.matches(&self.index, session)
            || !entry.available(
                &self.index,
                std::slice::from_ref(session),
                folder,
                Use::Compare,
            )
        {
            return Err(DENIED);
        }
        self.runner
            .submit(
                &self.index,
                session,
                installation,
                runner::Command {
                    owner: &lease.owner,
                    id: entry.command(),
                    binding,
                    scope: lease.scope,
                    access,
                    deadline: lease.expires,
                    mode: runner::Mode::comparison(folder),
                },
            )
            .map_err(|_| "未能启动照片比较，请检查安装记录和授权。")
    }

    pub(in crate::ui::plugins) fn finish_comparison(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        folder: Folder,
        ready: runner::Ready,
    ) -> Result<(), &'static str> {
        const REJECTED: &str = "照片比较请求已取消、未获批准或已失效。";
        let (_, current, _) = self.installation(profile, &lease.owner).ok_or(REJECTED)?;
        let (access, _) = lease.comparison(folder).ok_or(REJECTED)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(REJECTED)?;
        ready
            .finish(
                &self.index,
                session,
                &current,
                lease.scope,
                access,
                |commands| {
                    // Guest UI and titles are never rendered. Only a request for
                    // the host-owned panel can finish this action.
                    match commands {
                        [runner::HostCommand::OpenModal { modal }] if modal.id == PHOTO_COMPARE => {
                            Ok(())
                        }
                        _ => Err(REJECTED),
                    }
                },
            )
            .map_err(|_| REJECTED)?
    }

    pub(in crate::ui::plugins) fn submit_preview(
        &mut self,
        lease: &Lease,
        session: &mut Session,
        installation: iris_plugin_host::runner::Installation,
        command: &str,
    ) -> Result<iris_plugin_host::runner::Pending, &'static str> {
        use iris_plugin_host::runner::{Command, Mode};
        let (access, binding) = lease.notification().ok_or("缺少通知授权。")?;
        self.runner
            .submit(
                &self.index,
                session,
                installation,
                Command {
                    owner: &lease.owner,
                    id: command,
                    binding,
                    scope: lease.scope,
                    access,
                    deadline: lease.expires,
                    mode: Mode::PreviewNotifications,
                },
            )
            .map_err(|_| "暂时无法启动通知预览，请检查安装记录和权限。")
    }

    pub(in crate::ui::plugins) fn finish_preview(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        ready: iris_plugin_host::runner::Ready,
    ) -> Result<String, &'static str> {
        use iris_plugin_host::runner::HostCommand;
        const REJECTED: &str = "通知已取消或授权失效。";
        let (_, current, _) = self.installation(profile, &lease.owner).ok_or(REJECTED)?;
        let (access, _) = lease.notification().ok_or(REJECTED)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|s| lease.matches(&self.index, s))
            .ok_or(REJECTED)?;

        ready.finish(&self.index,session,&current,lease.scope,access,|commands|{
            let mut output=String::new();
            for command in commands {
                let (HostCommand::ShowToast{message} | HostCommand::ShowOsd{message})=command else{return Err(REJECTED);};
                if !output.is_empty(){output.push('\n');}
                output.push_str(message);
            }
            if output.is_empty(){Err("插件没有可显示的通知。")}else{Ok(output)}
        }).map_err(|_|"本次通知预览未完成，未应用其他操作。")?
    }
}
