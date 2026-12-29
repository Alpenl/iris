//! A view controls only the invocation it actually started. Never key a
//! delayed pause or cancellation by a reusable checkpoint id alone.
use super::{Call, CancelToken, Jobs};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone)]
pub struct Control {
    cancel: CancelToken,
    hold: Arc<AtomicBool>,
}

impl Control {
    pub(super) fn new(call: &Call) -> Self {
        Self {
            cancel: call.cancel_token().clone(),
            hold: Arc::default(),
        }
    }

    /// A running 20 ms audio frame can finish. Subsequent turns skip this
    /// item. Waiting does not extend the grant or the invocation deadline.
    pub fn set_paused(&self, paused: bool) {
        self.hold.store(paused, Ordering::Release);
    }

    pub fn paused(&self) -> bool {
        self.hold.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub(super) fn same_invocation(&self, other: &Self) -> bool {
        self.cancel.same_token(&other.cancel)
    }
}

impl Jobs {
    /// Obtain on the queue owner immediately after a successful start.
    pub fn control(&self, id: u64) -> Option<Control> {
        self.work
            .iter()
            .find(|w| w.record.id() == id && w.live())
            .map(|w| w.control.clone())
    }
}
