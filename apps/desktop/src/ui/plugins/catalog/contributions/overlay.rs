//! A viewport command has one non-transferable grant. Changing the visible
//! layer may reuse that same live grant, never extend it or add extra effects.
use super::{Access, Binding, Lease, PluginCenter, Session, runner};

const DENIED: &str = "画面叠层授权已失效，请检查插件和当前媒体。";

impl Lease {
    fn overlay(&self) -> Option<(runner::Mode, Access, &Binding)> {
        let [(approved, binding)] = self.grants.as_slice() else {
            return None;
        };
        let (mode, access) = runner::Mode::overlay(self.scope)?;
        (*approved == access).then_some((mode, access, binding))
    }
}

impl PluginCenter {
    pub(in crate::ui::plugins) fn submit_overlay(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        new_session: Option<&mut Session>,
        command: &str,
    ) -> Result<runner::Pending, &'static str> {
        let installation = self.installation(profile, &lease.owner).ok_or(DENIED)?;
        let (mode, access, binding) = lease.overlay().ok_or(DENIED)?;
        let session = match new_session {
            Some(session) if lease.matches(&self.index, session) => session,
            Some(_) => return Err(DENIED),
            None => self
                .sessions
                .iter_mut()
                .find(|session| lease.matches(&self.index, session))
                .ok_or(DENIED)?,
        };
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
            .map_err(|_| "未能启动画面叠层，请检查命令、安装记录和权限。")
    }

    pub(in crate::ui::plugins) fn finish_overlay(
        &mut self,
        profile: (u64, u64),
        lease: &Lease,
        ready: runner::Ready,
    ) -> Result<Vec<runner::OverlayNode>, &'static str> {
        let (_, current, _) = self.installation(profile, &lease.owner).ok_or(DENIED)?;
        let (_, access, _) = lease.overlay().ok_or(DENIED)?;
        let session = self
            .sessions
            .iter_mut()
            .find(|session| lease.matches(&self.index, session))
            .ok_or(DENIED)?;
        ready
            .finish(
                &self.index,
                session,
                &current,
                lease.scope,
                access,
                |commands| match commands {
                    [runner::HostCommand::SetOverlay { nodes }] => Ok(nodes.clone()),
                    _ => Err(DENIED),
                },
            )
            .map_err(|_| "该命令没有返回可显示的静态叠层。")?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::plugins::catalog::{Purpose, contributions::declared};
    use iris_plugin_host::{
        Capability, HostSupport,
        grants::{Requester, Scope},
        manifest::ManifestIndex,
    };
    use std::time::{Duration, Instant};

    #[test]
    fn overlay_offers_are_separate_from_previews_and_never_grant_settings_or_other_surfaces() {
        let mut index = ManifestIndex::default();
        let manifest = br#"{
            "id":"demo.viewport","name":"Viewport","version":"0.0.1","api_version":"0.0.9",
            "protocol":2,"abi":2,"entry":"plugin.wasm","settings_command_id":"configure",
            "commands":[{"id":"configure","title":"Preferences"},{"id":"ruler","title":"Ruler"}],
            "permissions":["ui_overlay","notifications","ui_status"]
        }"#;
        let owner = index.register(manifest).unwrap();
        let offers = declared(&index, &owner);
        assert_eq!(
            offers
                .iter()
                .filter(|o| o.purpose == Purpose::Overlay)
                .count(),
            1
        );
        let layer = &offers[0];
        assert_eq!(layer.purpose, Purpose::Overlay);
        assert_eq!(layer.title, "Ruler");
        assert_eq!(layer.required, [Capability::UiOverlay]);
        assert!(
            offers
                .iter()
                .any(|o| o.purpose == Purpose::Notifications && o.command == "ruler")
        );
        let host = HostSupport {
            wasm: true,
            capabilities: &[Capability::UiOverlay, Capability::UiStatus],
        };
        assert!(layer.supported(host, &[]));
        assert!(!layer.supported(host, &[Capability::UiStatus]));
        assert!(!layer.supported(
            HostSupport {
                wasm: false,
                ..host
            },
            &[]
        ));

        let scope = Scope::normal(1, 2, 3, 4);
        let (_, access) = runner::Mode::overlay(scope).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        let extra = Access::local(Capability::UiStatus, Requester::User, 4, 3);
        let (bad, _) = Lease::issue(&index, &owner, scope, until, [access, extra]).unwrap();
        assert!(bad.overlay().is_none());
        let (lease, mut session) = Lease::issue(&index, &owner, scope, until, [access]).unwrap();
        assert!(lease.overlay().is_some() && lease.matches(&index, &session));
        session.reload(Scope::normal(1, 2, 3, 5));
        assert!(!lease.matches(&index, &session));
        session
            .grant(&index, Requester::User, access, until)
            .unwrap();
        assert!(!lease.matches(&index, &session));
    }
}
