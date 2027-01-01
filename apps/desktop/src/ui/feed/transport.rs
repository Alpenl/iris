//! Resolve a media operation once. A late event can only reach the exact
//! player that owned the LoadId when the event was accepted.
use super::Desktop;
use crate::{platform::media_keys::Event, startup::Mode, ui::media_keys::Keys};
use futures::channel::oneshot;
use gpui::{App, Context, Global, KeyDownEvent, WeakEntity, Window};
use iris_app::{
    Action, Command, LoadId, OpenRequest, Phase, Receipt,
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
    keys: Keys,
    targets: TransportTargets,
    owners: Vec<Owner>,
    waiting: Vec<(Command, oneshot::Sender<bool>)>,
}

impl Global for MediaTargets {}

impl MediaTargets {
    pub(in crate::ui) fn install(mode: Mode, cx: &mut App) {
        if cx.try_global::<Self>().is_some() {
            return;
        }
        let keys = Keys::install(
            mode,
            cx,
            |event, cx| {
                let state = cx.global::<Self>();
                if !state.stops && state.keys.accepts(event, &state.targets) {
                    Desktop::dispatch_command(cx, Some(event));
                }
            },
            |cx, id| {
                let state = cx.try_global::<Self>()?;
                let owner = state.owner(id)?;
                (!state.stops && state.targets.target() == Some(id))
                    .then_some((owner.view, owner.session))
            },
        );
        cx.set_global(Self {
            keys,
            ..Self::default()
        });
    }

    pub(in crate::ui) fn quit(&mut self) {
        self.stops = true;
        self.keys = Keys::default();
        self.owners.clear();
        self.waiting.clear();
        self.targets = TransportTargets::default();
    }

    fn owner(&self, id: LoadId) -> Option<Owner> {
        self.owners.iter().find(|owner| owner.id == id).cloned()
    }

    pub(in crate::ui) fn exclusive_owner(
        &self,
        started: LoadId,
        session: u64,
    ) -> Option<gpui::EntityId> {
        if self.stops {
            return None;
        }
        let owner = self.targets.exclusive_owner(started, |id| {
            self.owners
                .iter()
                .any(|o| o.id == id && o.session == Some(session))
        })?;
        Some(self.owner(owner)?.view.upgrade()?.entity_id())
    }

    fn wake(&mut self, id: LoadId) {
        self.keys.update(&self.targets);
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
                state.keys.update(&state.targets);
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
        if state.stops || !state.targets.resume(command) {
            return;
        }
        if let Some(owner) = state.owner(command.id()) {
            let _ = owner.view.update(cx, |view, cx| {
                if view.profile.as_ref().map(|client| client.session_id()) == owner.session {
                    view.resume_source(command.id(), cx);
                }
            });
        }
        let state = cx.global_mut::<Self>();
        state.keys.update(&state.targets);
    }
}

impl Desktop {
    fn transport_session(&self) -> Option<u64> {
        self.profile.as_ref().map(|p| p.session_id())
    }

    fn transport_owner(&self, id: LoadId, attachment: bool, cx: &Context<Self>) -> Owner {
        Owner {
            id,
            attachment,
            view: cx.weak_entity(),
            session: self.transport_session(),
        }
    }

    pub(super) fn claim_transport(
        &self,
        request: &OpenRequest,
        attachment: bool,
        cx: &mut Context<Self>,
    ) {
        let id = request.id();
        let owner = self.transport_owner(id, attachment, cx);
        let state = cx.default_global::<MediaTargets>();
        if state.stops {
            return;
        }
        state.retire(id);
        state.owners.push(owner);
        state.targets.selected(request);
        state.keys.update(&state.targets);
    }

    pub(in crate::ui) fn transport_selected(
        &self,
        request: &OpenRequest,
        explicit: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.mode.reports_selection() {
            return;
        }
        let id = request.id();
        let explicit = explicit && !self.reference_mode().preview();
        let view = cx.entity_id();
        let next_owner = self.transport_owner(id, false, cx);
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
            if !explicit && owner.session == next_owner.session {
                owner.id = id;
                state.targets.advance(Some(old), id);
                state.wake(old);
                return;
            }
            state.retire(old);
        }
        if !explicit {
            state.targets.advance(None, id);
            state.owners.push(next_owner);
            return;
        }
        self.claim_transport(request, false, cx);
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
        let owner = self.transport_owner(id, false, cx);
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
        // Returning before the automatic pause was acknowledged can resume
        // from this callback instead of MediaTargets::release. Both paths
        // must still refer to the window and login that granted the pause.
        let view = cx.entity_id();
        let session = self.transport_session();
        let state = cx.default_global::<MediaTargets>();
        let Some(owner) = state.owners.iter().find(|owner| owner.id == id) else {
            return;
        };
        if owner.attachment || owner.view.entity_id() != view || !self.player.is_current(id) {
            return;
        }
        if self.player.state().still_image || owner.session != session {
            state.retire(id);
            return;
        }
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
        let state = cx.global_mut::<MediaTargets>();
        state.targets.observe(id, phase, receipts);
        state.wake(id);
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
            let state = cx.global_mut::<MediaTargets>();
            state.targets.resuming(command);
            state.keys.update(&state.targets);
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
                state.keys.update(&state.targets);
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
        let Some(state) = cx.try_global::<MediaTargets>() else {
            return false;
        };
        let Some(dispatch) =
            state
                .keys
                .local(event.keystroke.key.as_str(), event.is_held, &state.targets)
        else {
            return false;
        };
        window.prevent_default();
        cx.stop_propagation();
        if dispatch && self.mode.reports_selection() {
            Self::dispatch_transport(cx);
        }
        true
    }

    pub(super) fn dispatch_transport(cx: &mut App) {
        Self::dispatch_command(cx, None);
    }

    fn dispatch_command(cx: &mut App, event: Option<Event>) {
        let Some(state) = cx.try_global::<MediaTargets>() else {
            return;
        };
        let expected = state.selection();
        let playing = state.targets.playing_target();
        let Some(owner) = state.targets.target().and_then(|id| state.owner(id)) else {
            return;
        };
        cx.defer(move |cx| {
            let Some(state) = cx.try_global::<MediaTargets>() else {
                return;
            };
            if state.stops
                || state.selection() != expected
                || state.targets.playing_target() != playing
                || state.targets.transitioning(owner.id)
                || event.is_some_and(|event| !state.keys.accepts(event, &state.targets))
            {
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
