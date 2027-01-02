//! Only media commands, not the foreground application's keyboard stream.
#[cfg(any(target_os = "windows", test))]
mod buttons;
#[cfg(any(target_os = "macos", test))]
mod gate;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", target_os = "windows", test))]
mod listener;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", test))]
mod remote;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub(crate) use listener::Listener;

use gpui::{App, Entity, Render};
use iris_app::LoadId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Key {
    Play,
    Pause,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub generation: u64,
    pub key: Key,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Publication {
    /// Zero closes the input gate, including while a toggle is unconfirmed.
    pub generation: u64,
    /// Only the process playback state is shared, never the media identity.
    pub playing: Option<bool>,
}

/// A process-wide listener. Dropping it removes only this app's handlers.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub(crate) struct Listener(Box<dyn FnMut(Publication)>);

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
impl Listener {
    pub fn publish(&mut self, _target: Option<LoadId>, state: Publication) {
        (self.0)(state);
    }
    pub fn active(&self) -> bool {
        true
    }
}

pub(crate) fn listen<V: Render + 'static>(
    cx: &mut App,
    owner: impl Fn(&App, LoadId) -> Option<Entity<V>> + 'static,
    send: impl Fn(Event) -> bool + Send + Sync + 'static,
) -> Option<Listener> {
    #[cfg(any(target_os = "windows", target_os = "linux"))]
    {
        Some(Listener::new(cx, owner, send))
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (cx, owner);
        let mut listener = macos::Listener::new(send)?;
        Some(Listener(Box::new(move |state| listener.publish(state))))
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    {
        let _ = (cx, owner, send);
        None
    }
}
