//! M4-2e/f. An in-memory private inbox for already reviewed application
//! objects. The proof is a fixture label, never an authentication scheme.
//! Screenshot bytes model the approval boundary, not image decoding.
use iris_app::{
    FeedbackError, FeedbackPreview,
    diagnostics::{Channel, Diagnostics, Fault, Scope, Status},
};
use std::collections::BTreeMap;

const SCREENSHOT_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
struct Proof(u8);
const FIRST: Proof = Proof(1);
const OTHER: Proof = Proof(2);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Recipient {
    Maintainers,
    Security,
    PluginAuthor,
    Public,
}

#[derive(Debug, PartialEq, Eq)]
enum Refused {
    NotConfirmed,
    Offline,
    AttachmentsDisabled,
    Limit,
    UnknownResult,
    AlreadyReceived,
}

struct Letter {
    proof: Proof,
    text: String,
    screenshot: Option<Vec<u8>>,
    reply: Option<&'static str>,
    created: u16,
    closed: Option<u16>,
}

#[derive(PartialEq, Eq)]
enum Disconnect {
    BeforeCommit,
    AfterCommit,
}

#[derive(Default)]
struct Inbox {
    online: bool,
    attachments: bool,
    disconnect: Option<Disconnect>,
    day: u16,
    issued: u16,
    letters: BTreeMap<u16, Letter>,
}

impl Inbox {
    // The only simulated client action. No queue, auto-retry, use of an
    // account or fallback to a different recipient or smaller payload.
    fn confirm(
        &mut self,
        owner: &Diagnostics,
        report: &FeedbackPreview,
        recipient: Option<Recipient>,
        approved_screenshot: Option<&[u8]>,
        proof: Proof,
    ) -> Result<u16, Refused> {
        if recipient != Some(Recipient::Maintainers) || !report.current(owner) || !report.live() {
            return Err(Refused::NotConfirmed);
        }
        if approved_screenshot.is_some() && !self.attachments {
            return Err(Refused::AttachmentsDisabled);
        }
        self.receive(proof, report, approved_screenshot.as_slice())
    }

    fn receive(
        &mut self,
        proof: Proof,
        report: &FeedbackPreview,
        screenshots: &[&[u8]],
    ) -> Result<u16, Refused> {
        if !self.online {
            return Err(Refused::Offline);
        }
        if self.receipt(proof).is_some() {
            return Err(Refused::AlreadyReceived);
        }
        if !self.attachments && !screenshots.is_empty() {
            return Err(Refused::AttachmentsDisabled);
        }
        if report.author().chars().count() > 4_000
            || screenshots.len() > 1
            || screenshots
                .iter()
                .any(|s| s.is_empty() || s.len() > SCREENSHOT_BYTES)
        {
            return Err(Refused::Limit);
        }
        let disconnect = self.disconnect.take();
        if disconnect == Some(Disconnect::BeforeCommit) {
            return Err(Refused::UnknownResult);
        }
        self.issued += 1;
        self.letters.insert(
            self.issued,
            Letter {
                proof,
                text: report.text().to_owned(),
                screenshot: screenshots.first().map(|s| s.to_vec()),
                reply: None,
                created: self.day,
                closed: None,
            },
        );
        if disconnect == Some(Disconnect::AfterCommit) {
            Err(Refused::UnknownResult)
        } else {
            Ok(self.issued)
        }
    }

    fn receipt(&self, proof: Proof) -> Option<u16> {
        self.letters
            .iter()
            .find_map(|(&n, letter)| (letter.proof == proof).then_some(n))
    }

    fn read(&self, number: u16, proof: Option<Proof>) -> Option<&Letter> {
        self.letters
            .get(&number)
            .filter(|item| Some(item.proof) == proof)
    }

    fn delete_screenshot(&mut self, number: u16, proof: Option<Proof>) -> bool {
        self.letters
            .get_mut(&number)
            .filter(|letter| Some(letter.proof) == proof)
            .and_then(|letter| letter.screenshot.take())
            .is_some()
    }

    fn delete(&mut self, number: u16, proof: Option<Proof>) -> bool {
        self.read(number, proof).is_some() && self.letters.remove(&number).is_some()
    }

    fn close(&mut self, number: u16) {
        self.letters
            .get_mut(&number)
            .unwrap()
            .closed
            .get_or_insert(self.day);
    }

    fn advance(&mut self, days: u16) {
        self.day += days;
        self.letters.retain(|_, item| {
            if self.day >= item.created + 7 {
                item.screenshot = None;
            }
            self.day < item.created + 90 && item.closed.is_none_or(|day| self.day < day + 30)
        });
    }
}

fn guest() -> Diagnostics {
    let mut d = Diagnostics::new(Scope::Normal);
    for channel in [Channel::Usage, Channel::Errors] {
        d.set_available(channel, true);
        assert_eq!(d.status(channel), Status::Off);
    }
    d
}

const PRIVATE: Option<Recipient> = Some(Recipient::Maintainers);

#[test]
fn offline_or_unconfirmed_text_is_not_sent_when_reconnected_or_forwarded_elsewhere() {
    let d = guest();
    let mut inbox = Inbox::default();
    let draft = "界".repeat(4_000);
    let report = FeedbackPreview::new(&draft).unwrap();
    assert_eq!(
        FeedbackPreview::new(&(draft.clone() + "字")).err(),
        Some(FeedbackError::TooLong)
    );
    assert_eq!(
        inbox.confirm(&d, &report, PRIVATE, None, FIRST),
        Err(Refused::Offline)
    );
    inbox.online = true;
    assert!(inbox.receipt(FIRST).is_none());
    for destination in [
        None,
        Some(Recipient::Security),
        Some(Recipient::PluginAuthor),
        Some(Recipient::Public),
    ] {
        assert_eq!(
            inbox.confirm(&d, &report, destination, None, FIRST),
            Err(Refused::NotConfirmed)
        );
    }
    assert!(inbox.letters.is_empty());
    let n = inbox.confirm(&d, &report, PRIVATE, None, FIRST).unwrap();
    let item = inbox.read(n, Some(FIRST)).unwrap();
    assert_eq!(item.text, draft);
    assert!(item.screenshot.is_none());
    assert!(inbox.read(n, None).is_none());
}

#[test]
fn optional_error_summary_is_bound_to_the_reviewed_window_and_revocation() {
    let mut d = guest();
    let mut inbox = Inbox {
        online: true,
        ..Inbox::default()
    };
    d.record_open(&Err::<(), _>("synthetic://example.invalid/owner/clip.mov"));
    let mut report = FeedbackPreview::new("播放失败").unwrap();
    assert_eq!(report.text(), report.author());
    assert!(report.include_errors(&d));
    assert_eq!(report.text(), "播放失败\n\n本机错误摘要\nplayer open 1\n");
    assert_eq!(
        inbox.confirm(&guest(), &report, PRIVATE, None, FIRST),
        Err(Refused::NotConfirmed)
    );
    d.clear_local();
    d.record_error(Fault::Open);
    assert_eq!(
        inbox.confirm(&d, &report, PRIVATE, None, FIRST),
        Err(Refused::NotConfirmed)
    );
    assert!(inbox.letters.is_empty());
    let mut fresh = FeedbackPreview::new(report.author()).unwrap();
    assert!(fresh.include_errors(&d));
    let n = inbox.confirm(&d, &fresh, PRIVATE, None, FIRST).unwrap();
    assert_eq!(inbox.read(n, Some(FIRST)).unwrap().text, fresh.text());
    for channel in [Channel::Usage, Channel::Errors] {
        assert_eq!(d.status(channel), Status::Off);
        assert!(d.preview(channel, |_| panic!()).is_none());
    }
}

#[test]
fn disabled_and_oversized_attachments_fail_without_sending_the_text_or_enabling_retries() {
    let d = guest();
    let mut inbox = Inbox {
        online: true,
        ..Inbox::default()
    };
    let report = FeedbackPreview::new("缩放异常").unwrap();
    let pixels = vec![37; SCREENSHOT_BYTES + 1];
    let selected = &pixels[..SCREENSHOT_BYTES];
    assert_eq!(
        inbox.confirm(&d, &report, PRIVATE, Some(selected), FIRST),
        Err(Refused::AttachmentsDisabled)
    );
    assert_eq!(
        inbox.receive(FIRST, &report, &[selected]),
        Err(Refused::AttachmentsDisabled)
    );
    inbox.attachments = true;
    for files in [
        vec![pixels.as_slice()],
        vec![selected, selected],
        vec![&pixels[..0]],
    ] {
        assert_eq!(inbox.receive(FIRST, &report, &files), Err(Refused::Limit));
    }
    assert!(inbox.letters.is_empty());
    // Explicit removal and a fresh text-only decision after rejection.
    inbox.attachments = false;
    let n = inbox.confirm(&d, &report, PRIVATE, None, FIRST).unwrap();
    inbox.attachments = true;
    assert!(inbox.read(n, Some(FIRST)).unwrap().screenshot.is_none());
    let other = inbox
        .confirm(&d, &report, PRIVATE, Some(selected), OTHER)
        .unwrap();
    assert_eq!(
        inbox
            .read(other, Some(OTHER))
            .unwrap()
            .screenshot
            .as_deref(),
        Some(selected)
    );
    assert!(!inbox.delete_screenshot(other, None));
    assert!(!inbox.delete_screenshot(other, Some(FIRST)));
    assert!(inbox.delete_screenshot(other, Some(OTHER)));
    assert_eq!(
        inbox.receive(OTHER, &report, &[selected]),
        Err(Refused::AlreadyReceived)
    );
    let stored = inbox.read(other, Some(OTHER)).unwrap();
    assert!(stored.screenshot.is_none());
    assert_eq!(stored.text, report.text());
}

#[test]
fn timeout_before_commit_requires_a_receipt_check_and_a_new_choice_after_removal() {
    let d = guest();
    let mut inbox = Inbox {
        online: true,
        attachments: true,
        disconnect: Some(Disconnect::BeforeCommit),
        ..Inbox::default()
    };
    let report = FeedbackPreview::new("准备重新提交").unwrap();
    let mut selected = Some(b"reviewed image".as_slice());
    assert_eq!(
        inbox.confirm(&d, &report, PRIVATE, selected, FIRST),
        Err(Refused::UnknownResult)
    );
    assert!(inbox.receipt(FIRST).is_none());
    assert!(selected.take().is_some());
    inbox.advance(1);
    assert_eq!(
        inbox.confirm(&d, &report, None, selected, FIRST),
        Err(Refused::NotConfirmed)
    );
    assert!(inbox.letters.is_empty());
    let number = inbox
        .confirm(&d, &report, PRIVATE, selected, FIRST)
        .unwrap();
    let received = inbox.read(number, Some(FIRST)).unwrap();
    assert!(received.screenshot.is_none());
    assert_eq!(received.text, report.text());
    assert_eq!(inbox.issued, 1);
}

#[test]
fn uncertain_result_is_recovered_once_and_the_number_alone_never_grants_read_or_delete() {
    let d = guest();
    let report = FeedbackPreview::new("被确认的文字").unwrap();
    for selected in [None, Some(b"reviewed synthetic pixels".as_slice())] {
        let mut inbox = Inbox {
            online: true,
            attachments: true,
            disconnect: Some(Disconnect::AfterCommit),
            ..Inbox::default()
        };
        assert_eq!(
            inbox.confirm(&d, &report, PRIVATE, selected, FIRST),
            Err(Refused::UnknownResult)
        );
        let n = inbox.receipt(FIRST).unwrap();
        assert!(inbox.receipt(OTHER).is_none());
        assert_eq!(
            inbox.read(n, Some(FIRST)).unwrap().screenshot.as_deref(),
            selected
        );
        // Simulate a late duplicate arriving despite the successful lookup.
        assert_eq!(
            inbox.receive(FIRST, &report, &[]),
            Err(Refused::AlreadyReceived)
        );
        assert_eq!(inbox.issued, 1);
        inbox.letters.get_mut(&n).unwrap().reply = Some("仅供提交者查阅");
        for proof in [None, Some(OTHER)] {
            assert!(inbox.read(n, proof).is_none());
            assert!(!inbox.delete(n, proof));
        }
        assert_eq!(
            inbox.read(n, Some(FIRST)).unwrap().reply,
            Some("仅供提交者查阅")
        );
        assert!(inbox.delete(n, Some(FIRST)));
        assert!(inbox.read(n, Some(FIRST)).is_none());
        assert!(inbox.receipt(FIRST).is_none());
        assert!(inbox.letters.is_empty());
    }
}

#[test]
fn attachment_expiry_is_independent_and_closing_never_extends_the_original_ceiling() {
    let d = guest();
    let mut inbox = Inbox {
        online: true,
        attachments: true,
        ..Inbox::default()
    };
    let report = FeedbackPreview::new("耐久性测试").unwrap();
    let closed = inbox
        .confirm(&d, &report, PRIVATE, Some(b"pixels"), FIRST)
        .unwrap();
    let open = inbox.confirm(&d, &report, PRIVATE, None, OTHER).unwrap();
    let late = inbox.confirm(&d, &report, PRIVATE, None, Proof(3)).unwrap();
    inbox.advance(1);
    inbox.close(closed);
    inbox.advance(5);
    assert!(
        inbox
            .read(closed, Some(FIRST))
            .unwrap()
            .screenshot
            .is_some()
    );
    inbox.advance(1);
    let item = inbox.read(closed, Some(FIRST)).unwrap();
    assert!(item.screenshot.is_none());
    assert_eq!(item.text, report.text());
    inbox.advance(23);
    assert_eq!(inbox.receipt(FIRST), Some(closed));
    inbox.close(closed);
    inbox.advance(1);
    assert_eq!(inbox.receipt(FIRST), None);
    inbox.advance(58);
    inbox.close(late);
    assert_eq!(inbox.receipt(OTHER), Some(open));
    assert_eq!(inbox.receipt(Proof(3)), Some(late));
    inbox.advance(1);
    assert!(inbox.letters.is_empty());
}
