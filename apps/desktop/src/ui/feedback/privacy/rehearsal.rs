//! A single visit to the privacy page of a verified development fixture.
//! Keep the player's own counters, permissions and feedback drafts out of
//! the exercise. Only the explicit sample action produces synthetic events.
use super::receiver::{capture, events, receive};
use crate::{startup::Mode, ui::feedback::diagnostics};
use iris_app::diagnostics::{
    Channel::{self, Errors, Usage},
    Diagnostics, Preview, Status,
};
use std::ffi::{OsStr, OsString};

const CHANNELS: [Channel; 2] = [Usage, Errors];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    Consent(Channel, bool),
    Sample,
    Deliver,
}

impl Action {
    pub(in crate::ui::feedback) fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Consent(Usage, _) => ("feedback-usage", "使用统计"),
            Self::Consent(Errors, _) => ("feedback-automatic-errors", "自动错误摘要"),
            Self::Sample => ("feedback-sample", "生成合成样本"),
            Self::Deliver => ("feedback-deliver", "交给本机模拟接收方"),
        }
    }

    pub(in crate::ui::feedback) fn toggled(self) -> Option<bool> {
        match self {
            Self::Consent(_, enable) => Some(!enable),
            _ => None,
        }
    }
}

struct Review {
    ticket: Preview,
    body: String,
}

pub(in crate::ui::feedback) struct Rehearsal {
    session: Diagnostics,
    pending: [Option<Review>; 2],
    received: [Option<String>; 2],
}

impl Rehearsal {
    pub(in crate::ui::feedback) fn open(
        mode: Mode,
        fixture: bool,
        selector: impl FnOnce() -> Option<OsString>,
    ) -> Option<Self> {
        if !fixture || mode != Mode::Normal || selector().as_deref() != Some(OsStr::new("memory")) {
            return None;
        }
        let mut session = diagnostics(mode);
        session.set_local_recording(false);
        for channel in CHANNELS {
            session.set_available(channel, true);
        }
        Some(Self {
            session,
            pending: [None, None],
            received: [None, None],
        })
    }

    pub(in crate::ui::feedback) fn actions(&self) -> [Action; 3] {
        let [usage, errors] = CHANNELS
            .map(|channel| Action::Consent(channel, self.session.status(channel) == Status::Off));
        let next = if self.pending.iter().any(Option::is_some) {
            Action::Deliver
        } else {
            Action::Sample
        };
        [usage, errors, next]
    }

    /// The caller discards the entire exercise on an unavailable action,
    /// invalid review or receiver failure. There is no retry or fallback.
    pub(in crate::ui::feedback) fn perform(&mut self, action: Action) -> Option<&'static str> {
        if !self.actions().contains(&action) {
            return None;
        }
        self.received = [None, None];
        match action {
            Action::Consent(channel, enabled) => {
                self.session.set_consent(channel, enabled);
                self.pending[usize::from(channel == Errors)] = None;
                Some(if enabled {
                    "已开启此项演练，仅统计之后生成的样本。"
                } else {
                    "已关闭此项演练，已清除该项待发内容。"
                })
            }
            Action::Sample => {
                events(&mut self.session);
                for (slot, channel) in self.pending.iter_mut().zip(CHANNELS) {
                    let mut body = None;
                    if let Some(ticket) = self.session.preview(channel, |report| {
                        body = capture(report).and_then(|b| String::from_utf8(b).ok());
                    }) {
                        *slot = Some(Review {
                            ticket,
                            body: body?,
                        });
                    }
                }
                Some(if self.pending.iter().all(Option::is_none) {
                    "两项均已关闭，没有待发内容。"
                } else {
                    "已生成合成样本，请核对待发内容。"
                })
            }
            Action::Deliver => {
                for (index, channel) in CHANNELS.into_iter().enumerate() {
                    let Some(review) = self.pending[index].take() else {
                        continue;
                    };
                    let body = self.session.publish(review.ticket, |report| {
                        let actual = capture(report)?;
                        if actual != review.body.as_bytes() || !receive(channel, &actual) {
                            return None;
                        }
                        String::from_utf8(actual).ok()
                    })??;
                    self.received[index] = Some(body);
                }
                Some("本机模拟接收方已核对本次内容。")
            }
        }
    }

    pub(in crate::ui::feedback) fn document(&self) -> String {
        let pending = self
            .pending
            .each_ref()
            .map(|p| p.as_ref().map_or("无", |r| r.body.as_str()));
        let received = self
            .received
            .each_ref()
            .map(|p| p.as_deref().unwrap_or("无"));
        format!(
            "开发演练。只用合成数据，不联网，不写入资料。两项各自默认关闭。\n\
             关闭即清除该项待发内容，再开启不会补报。返回或关闭页面即清除本次演练。\n\
             待发使用统计：{}\n待发自动错误摘要：{}\n\
             本次接收使用统计：{}\n本次接收自动错误摘要：{}",
            pending[0], pending[1], received[0], received[1]
        )
    }
}

impl Drop for Rehearsal {
    fn drop(&mut self) {
        self.session.close();
    }
}

#[cfg(test)]
mod tests;
