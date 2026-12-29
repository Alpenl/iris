//! Resolve only the selected load's GPUI root, outside the caller's window
//! update. The one-slot wakeup coalesces publications, never user commands.
use super::{Controls, Event, Publication};
use gpui::{App, Entity, Render, Task};
use iris_app::LoadId;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

pub(crate) struct Listener {
    controls: Rc<RefCell<Controls>>,
    pending: Rc<Cell<Option<(LoadId, Publication)>>>,
    wake: async_channel::Sender<()>,
    _publisher: Task<()>,
}

impl Listener {
    pub fn new<V: Render + 'static>(
        cx: &mut App,
        owner: impl Fn(&App, LoadId) -> Option<Entity<V>> + 'static,
        send: impl Fn(Event) -> bool + Send + Sync + 'static,
    ) -> Self {
        let controls = Rc::new(RefCell::new(Controls::new(send)));
        let weak = Rc::downgrade(&controls);
        let pending = Rc::new(Cell::new(None));
        let next = Rc::clone(&pending);
        let (wake, receiver) = async_channel::bounded(1);
        let publisher = cx.spawn(async move |cx| {
            while receiver.recv().await.is_ok() {
                let Some((id, state)) = next.take() else {
                    continue;
                };
                let Some(controls) = weak.upgrade() else {
                    break;
                };
                cx.update(|cx| {
                    // App::with_window does not consult keyboard focus. The
                    // entity must still be this window's actual root.
                    let published = owner(cx, id).and_then(|entity| {
                        cx.with_window(entity.entity_id(), |window, _| {
                            if window.root::<V>().flatten().as_ref() != Some(&entity) {
                                return false;
                            }
                            controls.borrow_mut().publish(window, state);
                            true
                        })
                    });
                    if published != Some(true) {
                        controls.borrow_mut().close();
                    }
                });
            }
        });
        Self {
            controls,
            pending,
            wake,
            _publisher: publisher,
        }
    }

    pub fn publish(&self, target: Option<LoadId>, state: Publication) {
        // Invalidate the old delegate now, even if GPUI processes several
        // target changes before the publishing task runs.
        let next = target
            .filter(|_| state.playing.is_some())
            .map(|id| (id, state));
        self.pending.set(next);
        if next.is_some() {
            self.controls.borrow_mut().revoke();
            let _ = self.wake.try_send(());
        } else {
            self.controls.borrow_mut().close();
        }
    }

    pub fn active(&self) -> bool {
        self.controls.borrow().active()
    }
}
