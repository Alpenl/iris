//! A single-slot receiver with its own acceptance limits. A receipt number
//! is deliberately reused across independent inboxes and cannot grant access.
use super::{Action, Appearance, FeedbackPreview, Receipt, Reception};
use crate::ui::feedback::pixels;
use iris_app::feedback::ReceiptKey;
use iris_data::feedback::SCREENSHOT_BYTES;
use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};

const NUMBER: NonZeroU64 = NonZeroU64::MIN;
const DAY: Duration = Duration::from_secs(86_400);

struct Letter {
    key: ReceiptKey,
    text: Box<str>,
    screenshot: Option<Box<[u8]>>,
    created: Instant,
    closed: Option<Instant>,
}

impl Letter {
    fn expires(&self) -> Instant {
        let ceiling = self.created + 90 * DAY;
        self.closed.map_or(ceiling, |at| ceiling.min(at + 30 * DAY))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Expired {
    Screenshot,
    Report,
}

pub(super) struct Inbox {
    reception: Reception,
    letter: Option<Letter>,
}

impl Inbox {
    pub(super) fn new(reception: Reception) -> Self {
        Self {
            reception,
            letter: None,
        }
    }

    pub(super) fn accepts_screenshots(&self) -> bool {
        self.reception == Reception::TextAndScreenshot
    }

    pub(super) fn has_screenshot(&self) -> bool {
        self.letter.as_ref().is_some_and(|m| m.screenshot.is_some())
    }

    pub(super) fn is_open(&self) -> bool {
        self.letter.as_ref().is_some_and(|m| m.closed.is_none())
    }

    #[cfg(test)]
    pub(super) fn snapshot(&self) -> Option<(&str, Option<&[u8]>)> {
        self.letter
            .as_ref()
            .map(|m| (m.text.as_ref(), m.screenshot.as_deref()))
    }

    pub(super) fn next_cleanup(&self) -> Option<Instant> {
        let letter = self.letter.as_ref()?;
        Some(if letter.screenshot.is_some() {
            letter.created + 7 * DAY
        } else {
            letter.expires()
        })
    }

    pub(super) fn cleanup(&mut self, now: Instant) -> Option<Expired> {
        let letter = self.letter.as_mut()?;
        if now >= letter.expires() {
            self.letter = None;
            Some(Expired::Report)
        } else if now >= letter.created + 7 * DAY && letter.screenshot.take().is_some() {
            Some(Expired::Screenshot)
        } else {
            None
        }
    }

    pub(super) fn lookup(&self, key: &ReceiptKey) -> Receipt {
        if self.letter.as_ref().is_some_and(|m| &m.key == key) {
            Receipt::Received(NUMBER)
        } else {
            Receipt::Absent
        }
    }

    pub(super) fn receive(
        &mut self,
        key: &ReceiptKey,
        report: &FeedbackPreview,
        now: Instant,
    ) -> Receipt {
        if self.letter.is_some() {
            return self.lookup(key);
        }
        // Only normalized snapshots from the picker enter this process.
        // Bound the already-encoded PNG without decoding pixels on the UI thread.
        if !report.live()
            || report.author().chars().count() > FeedbackPreview::MAX_CHARS
            || report.screenshot().is_some_and(|png| {
                !self.accepts_screenshots()
                    || png.len() > SCREENSHOT_BYTES
                    || pixels::dimensions(png).is_none()
                    || !png.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
            })
        {
            return Receipt::Absent;
        }
        self.letter = Some(Letter {
            key: key.clone(),
            text: report.text().into(),
            screenshot: report.screenshot().map(Into::into),
            created: now,
            closed: None,
        });
        Receipt::Received(NUMBER)
    }

    pub(super) fn request(
        &mut self,
        number: NonZeroU64,
        key: &ReceiptKey,
        action: Action,
        now: Instant,
        a: Appearance,
    ) -> Option<&'static str> {
        let letter = self
            .letter
            .as_mut()
            .filter(|m| number == NUMBER && &m.key == key)?;
        Some(match action {
            Action::Reply if !letter.text.is_empty() => a.label(
                "本机模拟私密回复：已收到预览中的文字。",
                "Local mock private reply · We received the reviewed text.",
            ),
            Action::RemoveScreenshot => {
                letter.screenshot.take()?;
                a.label(
                    "模拟收件箱中的截图已删除。本机预览未改变。",
                    "Mock screenshot deleted. The local review is unchanged.",
                )
            }
            Action::Close => {
                letter.closed.get_or_insert(now);
                a.label(
                    "模拟结案。最多再保留 30 天，总计不超过 90 天。",
                    "Mock report closed. Retained for up to 30 more days, 90 days total.",
                )
            }
            Action::Delete => {
                self.letter = None;
                a.label(
                    "反馈已从模拟收件箱删除。本机预览未改变。",
                    "Mock report deleted. The local review is unchanged.",
                )
            }
            _ => return None,
        })
    }
}
