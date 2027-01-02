//! MPRIS follows the explicit playback owner, not the active compositor
//! window. Each load has its own revocable D-Bus object and connection.
mod bus;
mod player;

use super::{
    Event, Key, Publication,
    listener::Backend,
    remote::{Remote, SendEvent},
};
use gpui::{App, Window};
use iris_app::LoadId;
use std::sync::Arc;

pub(super) struct Controls {
    send: SendEvent,
    changes: async_channel::Sender<Option<Arc<Remote>>>,
}

impl Controls {
    pub(super) fn new(cx: &App, send: impl Fn(Event) -> bool + Send + Sync + 'static) -> Self {
        // Only snapshots coalesce. Button commands retain the application's
        // separate bounded receiver and generation checks.
        let (changes, receiver) = async_channel::bounded(1);
        let weak = changes.downgrade();
        let executor = cx.background_executor();
        let mut driver = Some(executor.spawn(bus::run(receiver, executor.clone())));
        cx.on_app_quit(move |_| {
            if let Some(changes) = weak.upgrade() {
                changes.close();
            }
            let driver = driver.take();
            async move {
                if let Some(driver) = driver {
                    driver.await;
                }
            }
        })
        .detach();
        Self {
            send: Arc::new(send),
            changes,
        }
    }
}

impl Backend for Controls {
    type Target = ();
    type Session = (LoadId, Arc<Remote>);
    type ActiveHandle = Arc<Remote>;

    fn extract_target(_: &Window) -> Option<Self::Target> {
        Some(())
    }

    fn session_load((id, _): &Self::Session) -> LoadId {
        *id
    }

    fn session_matches((old, _): &Self::Session, (): Self::Target, load: LoadId) -> bool {
        *old == load
    }

    fn open(&self, (): Self::Target, load: LoadId, state: Publication) -> Option<Self::Session> {
        (!self.changes.is_closed())
            .then(|| (load, Arc::new(Remote::new(state, Arc::clone(&self.send)))))
    }

    fn publish(
        &self,
        (_, remote): &mut Self::Session,
        state: Publication,
    ) -> Result<Option<Self::ActiveHandle>, ()> {
        if state.playing.is_none() || self.changes.is_closed() {
            return Err(());
        }
        remote.update(state);
        let _ = self.changes.force_send(Some(Arc::clone(remote)));
        Ok(Some(Arc::clone(remote)))
    }

    fn revoke_handle(
        &self,
        old_load: LoadId,
        remote: Self::ActiveHandle,
        next: Option<LoadId>,
    ) -> Option<Self::ActiveHandle> {
        if next != Some(old_load) {
            remote.retire();
            let _ = self.changes.force_send(None);
            None
        } else {
            remote.suspend();
            Some(remote)
        }
    }

    fn close_session(&self, (_, remote): Self::Session) {
        remote.retire();
        let _ = self.changes.force_send(None);
    }

    fn is_active(&self, active: Option<&Self::ActiveHandle>) -> bool {
        !self.changes.is_closed() && active.is_some_and(|r| r.active())
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.changes.close();
    }
}
