//! One private handoff for exactly one immutable review. No transport,
//! background queue, automatic replay, public destination or account.
use super::FeedbackPreview;
use crate::diagnostics::{Diagnostics, Scope};
use std::{
    num::NonZeroU64,
    sync::{Arc, Weak},
};
#[cfg(test)]
mod tests;

/// A capability for one in-process exchange. It cannot be derived from a
/// receipt number, formatted, persisted, or used as a network credential.
#[derive(Clone)]
pub struct ReceiptKey(Arc<()>);

impl PartialEq for ReceiptKey {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for ReceiptKey {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reception {
    Text,
    TextAndScreenshot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Receipt {
    /// An explicit refusal or an authoritative lookup that found no record.
    Absent,
    /// Includes timeouts, broken connections and unsuccessful lookups.
    Unknown,
    Received(NonZeroU64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    Ready,
    CheckReceipt,
    Received(NonZeroU64),
    Finished,
}

/// A delivery owns neither the reviewed text nor the attachment. Discarding
/// the review removes any chance to send it, but still permits a lookup.
pub struct Delivery {
    window: Weak<Scope>,
    review: Weak<FeedbackPreview>,
    reception: Reception,
    state: DeliveryState,
    key: Option<ReceiptKey>,
}

impl Delivery {
    pub fn new(
        review: &Arc<FeedbackPreview>,
        owner: &Diagnostics,
        reception: Reception,
    ) -> Option<Self> {
        if !review.current(owner) {
            return None;
        }
        Some(Self {
            window: owner.normal_window()?,
            review: Arc::downgrade(review),
            reception,
            state: DeliveryState::Ready,
            key: None,
        })
    }

    fn belongs_to(&self, owner: &Diagnostics) -> bool {
        owner
            .normal_window()
            .is_some_and(|w| w.ptr_eq(&self.window))
    }

    pub fn state(&self) -> DeliveryState {
        if self.window.strong_count() == 0 {
            DeliveryState::Finished
        } else {
            self.state
        }
    }

    pub fn can_confirm(&self, review: &Arc<FeedbackPreview>) -> bool {
        self.state() == DeliveryState::Ready
            && self.review.ptr_eq(&Arc::downgrade(review))
            && review.live()
            && review.screenshot().is_none_or(|png| {
                self.reception == Reception::TextAndScreenshot
                    && (1..=FeedbackPreview::MAX_SCREENSHOT_BYTES).contains(&png.len())
            })
    }

    /// Only a fresh, explicit choice can enter here. A changed recipient,
    /// expired local summary or removed attachment never falls back to text.
    pub fn confirm(
        &mut self,
        review: &Arc<FeedbackPreview>,
        owner: &Diagnostics,
        handoff: impl FnOnce(&ReceiptKey, &FeedbackPreview) -> Receipt,
    ) -> Option<DeliveryState> {
        if !self.belongs_to(owner) || !review.current(owner) || !self.can_confirm(review) {
            return None;
        }
        self.state = DeliveryState::CheckReceipt;
        let key = self.key.insert(ReceiptKey(Arc::new(())));
        let response = handoff(key, review);
        Some(self.apply(response))
    }

    pub fn check(
        &mut self,
        owner: &Diagnostics,
        lookup: impl FnOnce(&ReceiptKey) -> Receipt,
    ) -> Option<DeliveryState> {
        if !self.belongs_to(owner) || self.state != DeliveryState::CheckReceipt {
            return None;
        }
        let response = lookup(self.key.as_ref()?);
        Some(self.apply(response))
    }

    fn apply(&mut self, response: Receipt) -> DeliveryState {
        self.state = match response {
            Receipt::Unknown => DeliveryState::CheckReceipt,
            Receipt::Received(number) => DeliveryState::Received(number),
            Receipt::Absent => {
                self.key = None;
                DeliveryState::Ready
            }
        };
        self.state
    }

    pub fn access<R>(
        &self,
        owner: &Diagnostics,
        perform: impl FnOnce(NonZeroU64, &ReceiptKey) -> R,
    ) -> Option<R> {
        if !self.belongs_to(owner) {
            return None;
        }
        let DeliveryState::Received(number) = self.state else {
            return None;
        };
        Some(perform(number, self.key.as_ref()?))
    }

    pub fn finish(&mut self) {
        self.key = None;
        self.state = DeliveryState::Finished;
    }
}
