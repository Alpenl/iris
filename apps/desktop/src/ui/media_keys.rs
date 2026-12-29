//! One receiver per process. Native callbacks have no GPUI handle and never
//! select a window by focus. A desktop play button uses the same dispatcher.
mod route;

use super::Desktop;
use crate::{
    platform::media_keys::{self, Event, Listener},
    startup::Mode,
};
use gpui::{App, Task, WeakEntity};
use iris_app::{LoadId, transport_target::TransportTargets};
use route::Route;

type Owner = fn(&App, LoadId) -> Option<(WeakEntity<Desktop>, Option<u64>)>;

#[derive(Default)]
pub(super) struct Keys {
    listener: Option<Listener>,
    _receiver: Option<Task<()>>,
    route: Route,
}

impl Keys {
    pub fn install(
        mode: Mode,
        cx: &mut App,
        dispatch: impl Fn(Event, &mut App) + 'static,
        owner: Owner,
    ) -> Self {
        if mode != Mode::Normal {
            return Self::default();
        }
        let (sender, receiver) = async_channel::bounded(1);
        let resolve = move |cx: &App, id| {
            let (view, session) = owner(cx, id)?;
            let view = view.upgrade()?;
            let host = view.read(cx);
            (host.mode == Mode::Normal && host.profile.as_ref().map(|p| p.session_id()) == session)
                .then_some(view)
        };
        let Some(listener) =
            media_keys::listen(cx, resolve, move |event| sender.try_send(event).is_ok())
        else {
            return Self::default();
        };
        let task = cx.spawn(async move |cx| {
            while let Ok(event) = receiver.recv().await {
                cx.update(|cx| dispatch(event, cx));
            }
        });
        Self {
            listener: Some(listener),
            _receiver: Some(task),
            route: Route::default(),
        }
    }
    pub fn update(&mut self, targets: &TransportTargets) {
        if let Some(listener) = &mut self.listener
            && let Some(state) = self.route.update(targets)
        {
            listener.publish(targets.target(), state);
        }
    }
    fn active(&self) -> bool {
        self.listener.as_ref().is_some_and(Listener::active)
    }
    pub fn accepts(&self, event: Event, targets: &TransportTargets) -> bool {
        self.active() && self.route.accepts(event, targets)
    }
    /// None is an unrelated keyboard event. Some(false) consumes a repeat
    /// or a GPUI duplicate when the OS command center is already listening.
    pub fn local(&self, name: &str, held: bool, targets: &TransportTargets) -> Option<bool> {
        let key = route::local_key(name)?;
        Some(route::local_action(targets, key, self.active(), held))
    }
}
