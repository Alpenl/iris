//! MPRIS follows the explicit playback owner, not the active compositor
//! window. Each load has its own revocable D-Bus object and connection.
mod bus;
mod player;

use super::{
    Event, Key, Publication,
    remote::{Remote, SendEvent},
};
use gpui::{App, Window};
use iris_app::LoadId;
use std::sync::Arc;

pub(super) struct Controls {
    send: SendEvent,
    selected: Option<(LoadId, Arc<Remote>)>,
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
            selected: None,
            changes,
        }
    }

    pub(super) fn active(&self) -> bool {
        !self.changes.is_closed() && self.selected.as_ref().is_some_and(|(_, r)| r.active())
    }

    pub(super) fn close(&mut self) {
        if let Some((_, input)) = self.selected.take() {
            input.retire();
            let _ = self.changes.force_send(None);
        }
    }

    pub(super) fn revoke(&mut self, next: LoadId) {
        if let Some((id, current)) = &self.selected {
            if *id != next {
                self.close();
            } else {
                current.suspend();
            }
        }
    }

    pub(super) fn publish(&mut self, _: &Window, id: LoadId, state: Publication) {
        if state.playing.is_none() || self.changes.is_closed() {
            self.close();
            return;
        }
        if self.selected.as_ref().is_some_and(|(old, _)| *old != id) {
            self.close();
        }
        let (_, input) = self
            .selected
            .get_or_insert_with(|| (id, Arc::new(Remote::new(state, Arc::clone(&self.send)))));
        input.update(state);
        let _ = self.changes.force_send(Some(Arc::clone(input)));
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.close();
        self.changes.close();
    }
}
