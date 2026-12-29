//! Resolve a media operation once. A late event can only reach the exact
//! player that owned the LoadId when the event was accepted.
use super::Desktop;
use futures::channel::oneshot;
use gpui::{App, Context, Global, KeyDownEvent, WeakEntity, Window};
use iris_app::{
    Action, Command, LoadId, Phase, Receipt,
    transport_target::{PauseState, Selection, TransportTargets},
};

#[derive(Clone)]
struct Owner {
    id: LoadId,
    session: Option<u64>,
    view: WeakEntity<Desktop>,
    attachment: bool,
}

type Pause = (Command, oneshot::Receiver<bool>);

#[derive(Default)]
pub(in crate::ui) struct MediaTargets {
    stops: bool,
    targets: TransportTargets,
    owners: Vec<Owner>,
    waiting: Vec<(Command, oneshot::Sender<bool>)>,
}

impl Global for MediaTargets {}

impl MediaTargets {
    pub(in crate::ui) fn quit(&mut self) {
        self.stops = true;
        self.owners.clear();
        self.waiting.clear();
        self.targets = TransportTargets::default();
    }

    fn owner(&self, id: LoadId) -> Option<Owner> {
        self.owners.iter().find(|owner| owner.id == id).cloned()
    }

    fn wake(&mut self, id: LoadId) {
        if let Some(index) = self
            .waiting
            .iter()
            .position(|(command, _)| command.id() == id)
        {
            let state = self.targets.pause_state(self.waiting[index].0);
            if state != PauseState::Waiting {
                let (_, sender) = self.waiting.swap_remove(index);
                let _ = sender.send(state == PauseState::Confirmed);
            }
        }
    }

    fn retire(&mut self, id: LoadId) {
        self.owners.retain(|owner| owner.id != id);
        self.targets.retire(id);
        self.wake(id);
    }

    pub(super) fn selection(&self) -> Selection {
        self.targets.selection()
    }

    pub(super) fn pause(
        cx: &mut App,
        session: u64,
        expected: Selection,
    ) -> Result<Option<Pause>, ()> {
        let state = cx.global::<Self>();
        if state.stops
            || state.selection() != expected
            || state
                .owners
                .iter()
                .any(|o| o.session == Some(session) && state.targets.transitioning(o.id))
        {
            return Err(());
        }
        let Some(id) = state.targets.playing_target() else {
            return Ok(None);
        };
        let Some(owner) = state.owner(id).filter(|o| o.session == Some(session)) else {
            return Ok(None);
        };
        if owner.attachment || state.targets.interruptible() != Some(id) {
            return Err(());
        }
        owner
            .view
            .update(cx, |view, cx| {
                if view
                    .profile
                    .as_ref()
                    .is_none_or(|client| client.session_id() != session)
                    || view.player.phase() != Phase::Playing
                    || !view.player.is_current(id)
                {
                    return Err(());
                }
                let command = view.toggle_source(id).ok_or(())?;
                let state = cx.global_mut::<Self>();
                if !state.targets.interrupt(command) {
                    return Err(());
                }
                let (sender, received) = oneshot::channel();
                state.waiting.push((command, sender));
                Ok(Some((command, received)))
            })
            .map_err(|_| ())?
    }

    pub(super) fn held(&self, command: Command) -> bool {
        self.targets.pause_state(command) == PauseState::Confirmed
    }

    pub(super) fn abandon(&mut self, command: Command) {
        self.targets.abandon(command);
        self.wake(command.id());
    }

    /// Invoke on the foreground after releasing the caller's borrow.
    pub(super) fn release(cx: &mut App, command: Command) {
        let state = cx.global_mut::<Self>();
        if !state.targets.resume(command) {
            return;
        }
        if let Some(owner) = state.owner(command.id()) {
            let _ = owner.view.update(cx, |view, cx| {
                if view.profile.as_ref().map(|client| client.session_id()) == owner.session {
                    view.resume_source(command.id(), cx);
                }
            });
        }
    }
}

impl Desktop {
    pub(super) fn claim_transport(&self, id: LoadId, attachment: bool, cx: &mut Context<Self>) {
        let owner = Owner {
            id,
            attachment,
            view: cx.weak_entity(),
            session: self.profile.as_ref().map(|p| p.session_id()),
        };
        let state = cx.default_global::<MediaTargets>();
        if state.stops {
            return;
        }
        state.retire(id);
        state.owners.push(owner);
        state.targets.selected(id);
    }

    pub(in crate::ui) fn transport_selected(
        &self,
        id: LoadId,
        explicit: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.mode.reports_selection() {
            return;
        }
        let view = cx.entity_id();
        let handle = cx.weak_entity();
        let state = cx.default_global::<MediaTargets>();
        if state.stops {
            return;
        }
        if let Some(owner) = state
            .owners
            .iter_mut()
            .find(|o| o.view.entity_id() == view && !o.attachment)
        {
            let old = owner.id;
            if !explicit && owner.session == self.profile.as_ref().map(|p| p.session_id()) {
                owner.id = id;
                state.targets.advance(Some(old), id);
                state.wake(old);
                return;
            }
            state.retire(old);
        }
        if !explicit {
            state.targets.advance(None, id);
            state.owners.push(Owner {
                id,
                attachment: false,
                session: self.profile.as_ref().map(|p| p.session_id()),
                view: handle,
            });
            return;
        }
        self.claim_transport(id, false, cx);
    }

    pub(in crate::ui) fn transport_retired(&self, id: LoadId, cx: &mut Context<Self>) {
        cx.default_global::<MediaTargets>().retire(id);
    }

    pub(in crate::ui) fn transport_detach(&self, cx: &mut Context<Self>) {
        let view = cx.entity_id();
        let state = cx.default_global::<MediaTargets>();
        while let Some(owner) = state
            .owners
            .iter()
            .find(|o| o.view.entity_id() == view && !o.attachment)
        {
            state.retire(owner.id);
        }
    }

    pub(in crate::ui) fn transport_submitted(&self, command: Command, cx: &mut Context<Self>) {
        if !self.mode.reports_selection() {
            return;
        }
        let id = command.id();
        let owner = Owner {
            id,
            attachment: false,
            view: cx.weak_entity(),
            session: self.profile.as_ref().map(|p| p.session_id()),
        };
        let state = cx.default_global::<MediaTargets>();
        if state.stops {
            return;
        }
        // An auto-advanced row can acquire control via the first explicit
        // user command, even though the transition did not select it.
        if state.owner(id).is_none() {
            if !self.player.is_current(id) {
                return;
            }
            state.owners.push(owner);
        }
        state.targets.submitted(command);
        state.wake(id);
    }

    pub(in crate::ui) fn transport_observed(
        &mut self,
        id: LoadId,
        receipts: &[Receipt],
        cx: &mut Context<Self>,
    ) {
        if self.player.state().still_image {
            self.transport_retired(id, cx);
            return;
        }
        let state = cx.default_global::<MediaTargets>();
        let release = state.targets.observe(id, self.player.phase(), receipts);
        state.wake(id);
        if release.is_some() {
            self.resume_source(id, cx);
        }
    }

    pub(super) fn clip_observed(
        &self,
        id: LoadId,
        phase: Phase,
        receipts: &[Receipt],
        cx: &mut Context<Self>,
    ) {
        cx.global_mut::<MediaTargets>()
            .targets
            .observe(id, phase, receipts);
    }

    fn toggle_source(&mut self, id: LoadId) -> Option<Command> {
        let media = self.media.as_ref().filter(|m| m.id() == id)?;
        let command = self.player.command(Action::Toggle)?;
        if command.id() != id || command.action() != Action::Toggle {
            return None;
        }
        media.send(command).ok()?;
        Some(command)
    }

    fn resume_source(&mut self, id: LoadId, cx: &mut Context<Self>) {
        if !self.player.is_current(id) || self.player.phase() != Phase::Paused {
            return;
        }
        if let Some(command) = self.toggle_source(id) {
            cx.global_mut::<MediaTargets>().targets.resuming(command);
        } else {
            self.message = Some(self.appearance.label(
                "未能恢复原播放，请手动继续",
                "Unable to resume. Continue playback manually.",
            ));
            cx.notify();
        }
    }

    pub(in crate::ui) fn interrupt_feed(&mut self, cx: &mut Context<Self>) {
        self.stop_clip(false, cx);
        let Some(id) = self.media.as_ref().map(|m| m.id()) else {
            return;
        };
        let state = cx.default_global::<MediaTargets>();
        let can_pause = state.targets.exclude(id);
        state.wake(id);
        if can_pause && self.player.phase() == Phase::Playing && !self.player.state().still_image {
            if let Some(command) = self.toggle_source(id) {
                state.targets.excluded(command);
            } else {
                self.message = Some(self.appearance.label(
                    "未能暂停此窗口的播放",
                    "Unable to pause playback in this window",
                ));
                cx.notify();
            }
        }
    }

    pub(in crate::ui) fn transport_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            event.keystroke.key.as_str(),
            "mediaplaypause" | "media-play-pause"
        ) {
            return false;
        }
        window.prevent_default();
        cx.stop_propagation();
        if !event.is_held {
            Self::dispatch_transport(cx);
        }
        true
    }

    pub(super) fn dispatch_transport(cx: &mut App) {
        let state = cx.global::<MediaTargets>();
        let expected = state.selection();
        let Some(owner) = state.targets.target().and_then(|id| state.owner(id)) else {
            return;
        };
        cx.defer(move |cx| {
            if cx.global::<MediaTargets>().selection() != expected {
                return;
            }
            let _ = owner.view.update(cx, |host, cx| {
                if !host.mode.reports_selection()
                    || host.profile.as_ref().map(|p| p.session_id()) != owner.session
                {
                    return;
                }
                if owner.attachment {
                    host.toggle_feed_clip(owner.id, cx);
                } else if let Some(command) = host.toggle_source(owner.id) {
                    host.transport_submitted(command, cx);
                    host.submitted_progress(command, Action::Toggle);
                }
            });
        });
    }
}
