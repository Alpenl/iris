//! Activation retains the exact user decisions. A matching package name,
//! command or replacement grant cannot take over an existing panel.
use super::{Capability as Cap, Command, Desktop, Target};
use gpui::Context;
use iris_data::ProfileMode;
use iris_plugin_host::{
    grants::{Access, Binding, Requester, Scope},
    highlights::{ErrorCode, Host, Invocation, native::Authorization},
    manifest::{ManifestIndex, Registration},
    session::Session,
};
use std::sync::Arc;

pub(in crate::ui) fn access(scope: Scope, target: Target, cap: Cap) -> Option<Access> {
    let Scope::Normal {
        profile,
        window,
        view,
        media,
    } = scope
    else {
        return None;
    };
    if target.mode != ProfileMode::Normal
        || profile == 0
        || profile != target.media.profile.0
        || target.session == 0
        || window == 0
        || view == 0
        || media == 0
        || target.media.content.0 == 0
        || target.media.revision.0 == 0
    {
        return None;
    }
    Some(Access::local(
        cap,
        Requester::User,
        media,
        target.media.revision.0,
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Highlight(Command),
    Editor,
    Minutes,
}

pub(in crate::ui) struct Contribution {
    pub(super) auth: Authorization,
    pub(super) target: Target,
    pub(super) mode: Mode,
    pub(super) primary: Cap,
    pub(super) name: String,
}

impl Contribution {
    pub(in crate::ui) fn bind(
        index: &ManifestIndex,
        session: &Session,
        owner: &Registration,
        scope: Scope,
        instance: u64,
        command: &str,
        target: Target,
    ) -> Result<Self, &'static str> {
        let manifest = index.get(owner).ok_or(super::DENIED)?;
        let panel = manifest.dock_panels.iter().any(|p| p.id == command);
        let named = manifest.commands.iter().any(|c| c.id == command);
        let high = [
            Command::NextHighlight,
            Command::PlayHighlights,
            Command::NoteHighlight,
        ]
        .into_iter()
        .find(|cmd| named && cmd.id() == command);
        let sender = manifest.dependencies.iter().any(|item| {
            item.id == "iris.notes"
                && item.github_spec.is_none()
                && item
                    .contract
                    .as_ref()
                    .is_some_and(|c| c.id == "notes.append" && c.version == 1)
        });
        let issued = |cap| access(scope, target, cap).filter(|a| session.bind(index, *a).is_ok());
        let (mode, primary, caps) = if let Some(high) = high {
            let primary = if high == Command::NoteHighlight {
                Cap::ReadState
            } else {
                Cap::ControlPlayback
            };
            if !panel || issued(Cap::UiDockPanel).is_none() {
                return Err(super::DENIED);
            }
            let mut caps = vec![Cap::UiDockPanel, Cap::ReadState, Cap::ReadMediaAudio];
            if primary == Cap::ControlPlayback {
                caps.push(primary);
            }
            (Mode::Highlight(high), primary, caps)
        } else if panel && issued(Cap::ReadState).is_some() && issued(Cap::UiDockPanel).is_some() {
            (
                Mode::Editor,
                Cap::UiDockPanel,
                vec![
                    Cap::UiDockPanel,
                    Cap::ReadState,
                    Cap::ReadSubtitleCue,
                    Cap::InsertVideoFrame,
                    Cap::TranscribeAudio,
                ],
            )
        } else if sender && command.is_empty() {
            let cap = [
                Cap::UiDockPanel,
                Cap::UiSidebar,
                Cap::UiToolbar,
                Cap::UiModal,
            ]
            .into_iter()
            .find(|c| issued(*c).is_some())
            .ok_or(super::DENIED)?;
            (Mode::Minutes, cap, vec![cap])
        } else {
            return Err(super::DENIED);
        };
        let auth = Authorization::capture(
            index,
            session,
            owner,
            scope,
            instance,
            caps.into_iter().filter_map(issued),
        )
        .map_err(|_| super::DENIED)?;
        if !auth.contains(primary) {
            return Err(super::DENIED);
        }
        Ok(Self {
            auth,
            target,
            mode,
            primary,
            name: manifest.name.clone(),
        })
    }

    /// Recheck the exact surface captured before submitting the guest command.
    pub(in crate::ui) fn approved_panel(
        &self,
        owner: &Registration,
        scope: Scope,
        target: Target,
        command: &str,
    ) -> bool {
        self.auth.owner() == owner
            && self.auth.scope() == scope
            && self.target == target
            && self.auth.contains(Cap::UiDockPanel)
            && match self.mode {
                Mode::Highlight(action) => action.id() == command,
                Mode::Editor => command == "study",
                Mode::Minutes => false,
            }
    }

    pub(super) fn live(&self, view: &Desktop, cx: &Context<Desktop>) -> bool {
        view.current_progress() == Some(self.target)
            && view.command_owner() == Some(self.target.load)
            && view.approved_study(&self.auth, self.target, cx)
    }

    pub(super) fn call<T>(
        &self,
        view: &Desktop,
        cap: Cap,
        cx: &mut Context<Desktop>,
        effect: impl FnOnce(&mut Host<'_>, &Binding) -> Result<T, ErrorCode>,
    ) -> Result<T, ErrorCode> {
        if !self.live(view, cx) {
            return Err(ErrorCode::Denied);
        }
        view.plugin_center.update(cx, |center, cx| {
            let result =
                center.edit(|index, sessions| self.auth.with(index, sessions, cap, effect));
            cx.notify();
            result.unwrap_or(Err(ErrorCode::Denied))
        })
    }

    pub(super) fn lease(
        &self,
        view: &Desktop,
        cap: Cap,
        cx: &mut Context<Desktop>,
    ) -> Option<Arc<Invocation>> {
        if !self.live(view, cx) {
            return None;
        }
        view.plugin_center.update(cx, |center, cx| {
            let live = center.edit(|index, sessions| self.auth.lease(index, sessions, cap).ok());
            cx.notify();
            live.flatten().map(Arc::new)
        })
    }
}
