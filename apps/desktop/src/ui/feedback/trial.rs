//! One private, in-memory exchange per review on the explicit development
//! profile. There is no endpoint, persistent account, worker or retry queue.
mod inbox;
#[cfg(test)]
mod tests;

use super::{Appearance, Mode};
use inbox::Inbox;
use iris_app::{
    FeedbackPreview,
    diagnostics::Diagnostics,
    feedback::{Delivery, DeliveryState, Receipt, Reception},
};
use std::{ffi::OsString, sync::Arc, time::Instant};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Confirm,
    LoseReceipt,
    Check,
    Reply,
    RemoveScreenshot,
    Close,
    Delete,
}

impl Action {
    pub(super) fn label(self, a: Appearance) -> (&'static str, &'static str) {
        match self {
            Self::Confirm => (
                "feedback-trial-confirm",
                a.label("确认交给本机模拟收件箱", "Confirm local mock delivery"),
            ),
            Self::LoseReceipt => (
                "feedback-trial-interrupt",
                a.label(
                    "确认模拟交付并中断回执",
                    "Confirm mock delivery and interrupt receipt",
                ),
            ),
            Self::Check => (
                "feedback-trial-check",
                a.label("核对本机回执", "Check local receipt"),
            ),
            Self::Reply => (
                "feedback-trial-reply",
                a.label("查看模拟私密回复", "Read mock private reply"),
            ),
            Self::RemoveScreenshot => (
                "feedback-trial-remove",
                a.label("删除模拟收件箱中的截图", "Delete mock inbox screenshot"),
            ),
            Self::Close => (
                "feedback-trial-close",
                a.label("模拟结案", "Simulate closure"),
            ),
            Self::Delete => (
                "feedback-trial-delete",
                a.label("删除模拟收件箱中的反馈", "Delete mock inbox report"),
            ),
        }
    }
}

pub(super) struct Trial {
    delivery: Delivery,
    inbox: Inbox,
}

impl Trial {
    pub(super) fn open(
        mode: Mode,
        fixture: bool,
        selector: impl FnOnce() -> Option<OsString>,
        review: &Arc<FeedbackPreview>,
        owner: &Diagnostics,
    ) -> Option<Self> {
        if mode != Mode::Normal || !fixture {
            return None;
        }
        let reception = match selector()?.to_str()? {
            "memory" => Reception::Text,
            "memory-png" => Reception::TextAndScreenshot,
            _ => return None,
        };
        Some(Self {
            delivery: Delivery::new(review, owner, reception)?,
            inbox: Inbox::new(reception),
        })
    }

    pub(super) fn actions(&self, review: &Arc<FeedbackPreview>) -> Vec<Action> {
        use Action::*;
        match self.delivery.state() {
            DeliveryState::Ready if self.delivery.can_confirm(review) => vec![Confirm, LoseReceipt],
            DeliveryState::CheckReceipt => vec![Check],
            DeliveryState::Received(_) => {
                let mut choices = vec![Reply];
                if self.inbox.has_screenshot() {
                    choices.push(RemoveScreenshot);
                }
                if self.inbox.is_open() {
                    choices.push(Close);
                }
                choices.push(Delete);
                choices
            }
            _ => vec![],
        }
    }

    pub(super) fn description(&self, a: Appearance) -> String {
        let who = a.label(
            "仅供本机演练。模拟接收方为 Iris 维护者。返回编辑或关闭反馈即清空模拟收件箱，不联网。",
            "Local rehearsal for the Iris maintainers only. Editing or closing feedback clears the mock inbox. No network access.",
        );
        let state = match self.delivery.state() {
            DeliveryState::Ready if self.inbox.accepts_screenshots() => a.label(
                "确认后接收预览中的文字和所选截图。",
                "Confirm to include the reviewed text and any selected screenshot.",
            ),
            DeliveryState::Ready => a.label(
                "只接收文字。若已附截图，须返回修改、移除截图并重新预览。",
                "Text only. If a screenshot is attached, remove it and review again.",
            ),
            DeliveryState::CheckReceipt => a.label(
                "交付结果未知，请先核对回执。不会自动重发。",
                "Delivery unknown. Check the receipt first. No automatic retry.",
            ),
            DeliveryState::Received(n) => {
                let receipt = a.label("模拟回执", "Mock receipt");
                let status = if self.inbox.is_open() {
                    a.label("处理中", "Open")
                } else {
                    a.label("已结案", "Closed")
                };
                return format!("{who} {receipt} #{n} · {status}");
            }
            DeliveryState::Finished => a.label("演练已结束。", "Rehearsal ended."),
        };
        format!("{who} {state}")
    }

    pub(super) fn perform(
        &mut self,
        action: Action,
        review: &Arc<FeedbackPreview>,
        owner: &Diagnostics,
        now: Instant,
        a: Appearance,
    ) -> Option<&'static str> {
        use Action::*;
        if !self.actions(review).contains(&action) {
            return None;
        }
        self.inbox.cleanup(now);
        let state = match action {
            Confirm | LoseReceipt => self.delivery.confirm(review, owner, |key, report| {
                let result = self.inbox.receive(key, report, now);
                if action == LoseReceipt && matches!(result, Receipt::Received(_)) {
                    Receipt::Unknown
                } else {
                    result
                }
            })?,
            Check => self.delivery.check(owner, |key| self.inbox.lookup(key))?,
            Reply | RemoveScreenshot | Close | Delete => {
                let result = self.delivery.access(owner, |number, key| {
                    self.inbox.request(number, key, action, now, a)
                })?;
                if result.is_none() || action == Delete {
                    self.delivery.finish();
                }
                return Some(result.unwrap_or_else(|| {
                    a.label(
                        "模拟记录已过期或不可访问。",
                        "Mock record expired or unavailable.",
                    )
                }));
            }
        };
        Some(match state {
            DeliveryState::Ready => a.label(
                "本机模拟收件箱没有收到反馈。再次交付需重新确认。",
                "No mock record found. A new confirmation is required.",
            ),
            DeliveryState::CheckReceipt => a.label(
                "模拟回执中断，请先核对结果。",
                "Mock receipt interrupted. Check the result first.",
            ),
            DeliveryState::Received(_) => a.label(
                "已核实本机模拟回执，没有向外发送。",
                "Local mock receipt verified. Nothing left this device.",
            ),
            DeliveryState::Finished => return None,
        })
    }
}
