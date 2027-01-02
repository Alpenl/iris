use super::{Action::*, *};
use crate::ui::feedback::{export::Review, picture};
use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use iris_app::diagnostics::{Channel, Fault, Scope, Status};
use iris_base::rt::CancelToken;
use std::{fs, num::NonZeroU64, time::Duration};

fn open(report: &Arc<FeedbackPreview>, d: &Diagnostics, selector: &str) -> Trial {
    Trial::open(Mode::Normal, true, || Some(selector.into()), report, d).unwrap()
}

fn screenshot() -> Arc<[u8]> {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("synthetic-secret.png");
    let mut bytes = vec![];
    PngEncoder::new(&mut bytes)
        .write_image(&[2, 3, 4, 0], 1, 1, ExtendedColorType::Rgba8)
        .unwrap();
    bytes.extend_from_slice(b"synthetic-trailer");
    fs::write(&path, bytes).unwrap();
    let selected = picture::read(&path, &CancelToken::new()).unwrap().mount();
    fs::write(&path, b"replacement").unwrap();
    assert!(!selected.png.windows(9).any(|w| w == b"synthetic"));
    selected.png
}

#[test]
fn a_normal_fixture_and_exact_memory_selector_are_both_required() {
    let d = Diagnostics::new(Scope::Normal);
    let text = Arc::new(FeedbackPreview::new("字幕丢失", &d).unwrap());
    for (mode, fixture) in [
        (Mode::Normal, false),
        (Mode::Private, true),
        (Mode::Safe, true),
        (Mode::Probe, true),
    ] {
        assert!(Trial::open(mode, fixture, || panic!(), &text, &d).is_none());
    }
    for selector in [
        None,
        Some(""),
        Some("memory "),
        Some("https://example.invalid"),
    ] {
        assert!(Trial::open(Mode::Normal, true, || selector.map(Into::into), &text, &d).is_none());
    }
    for scope in [Scope::Private, Scope::Safe] {
        let restricted = Diagnostics::new(scope);
        assert!(
            Trial::open(
                Mode::Normal,
                true,
                || Some("memory".into()),
                &text,
                &restricted
            )
            .is_none()
        );
    }
    for selector in ["memory", "memory-png"] {
        let trial = open(&text, &d, selector);
        assert!(trial.inbox.snapshot().is_none());
        assert_eq!(trial.actions(&text), [Confirm, LoseReceipt]);
        for english in [true, false] {
            let a = Appearance::default().with_english(english);
            assert!(
                trial
                    .description(a)
                    .contains(a.label("不联网", "No network"))
            );
            for action in [
                Confirm,
                LoseReceipt,
                Check,
                Reply,
                RemoveScreenshot,
                Close,
                Delete,
            ] {
                let (id, hint) = action.label(a);
                assert!(id.starts_with("feedback-trial-"));
                assert!(!hint.is_empty());
            }
        }
    }
}

#[test]
fn staged_picture_and_summary_are_identical_to_export_and_a_lost_receipt_never_replays() {
    let mut d = Diagnostics::new(Scope::Normal);
    d.record_error(Fault::Surface);
    let mut details = iris_app::feedback::FeedbackDetails::default();
    assert!(details.attach_email("reply@example.invalid"));
    details.environment = true;
    let mut report = FeedbackPreview::with_details("画面空白", &details, &d, false).unwrap();
    assert_eq!(report.author(), "画面空白");
    assert!(report.text().contains("reply@example.invalid"));
    assert!(
        report
            .text()
            .contains(&iris_app::feedback::FeedbackDetails::environment_text())
    );
    assert!(report.include_errors(&d));
    let review = Review::new(report, Some(screenshot()));
    let Review::Feedback(report) = &review else {
        panic!()
    };
    let iris_data::feedback::Document::Feedback { text, screenshot } = review.document() else {
        panic!()
    };
    let now = Instant::now();
    let a = Appearance::default();
    let mut trial = open(report, &d, "memory-png");
    trial.perform(LoseReceipt, report, &d, now, a).unwrap();
    assert_eq!(trial.inbox.snapshot(), Some((text, screenshot)));
    assert_eq!(trial.actions(report), [Check]);
    for action in [Confirm, LoseReceipt, Reply, Delete] {
        assert!(trial.perform(action, report, &d, now, a).is_none());
    }
    let peer = Diagnostics::new(Scope::Normal);
    assert!(trial.perform(Check, report, &peer, now, a).is_none());
    d.clear_local();
    trial.perform(Check, report, &d, now, a).unwrap();
    assert!(trial.description(a).contains("#1"));
    assert!(
        trial
            .perform(Reply, report, &d, now, a)
            .unwrap()
            .contains("模拟私密回复")
    );
    trial.perform(RemoveScreenshot, report, &d, now, a).unwrap();
    assert_eq!(trial.inbox.snapshot(), Some((text, None)));
    assert!(report.screenshot().is_some());
    assert_eq!(trial.actions(report), [Reply, Close, Delete]);
    trial.perform(Delete, report, &d, now, a).unwrap();
    assert!(trial.inbox.snapshot().is_none());
    assert!(trial.actions(report).is_empty());
    for channel in [Channel::Usage, Channel::Errors] {
        assert_eq!(d.status(channel), Status::Unavailable);
    }
}

#[test]
fn both_ends_refuse_disabled_or_invalid_images_without_sending_partial_reports() {
    let d = Diagnostics::new(Scope::Normal);
    let a = Appearance::default();
    let now = Instant::now();
    let image = Arc::new(
        FeedbackPreview::new("缩放异常", &d)
            .unwrap()
            .with_screenshot(Some(screenshot())),
    );
    let text = Arc::new(FeedbackPreview::new(image.author(), &d).unwrap());
    let mut disabled = open(&image, &d, "memory");
    assert!(disabled.actions(&image).is_empty());
    assert!(disabled.perform(Confirm, &text, &d, now, a).is_none());
    assert!(disabled.perform(Confirm, &image, &d, now, a).is_none());
    let mut trial = open(&image, &d, "memory-png");
    trial.inbox = Inbox::new(Reception::Text);
    trial.perform(Confirm, &image, &d, now, a).unwrap();
    assert!(trial.inbox.snapshot().is_none());
    assert!(trial.perform(Confirm, &text, &d, now, a).is_none());
    let invalid = Arc::new(
        FeedbackPreview::new("损坏", &d)
            .unwrap()
            .with_screenshot(Some(Arc::from(&b"bad"[..]))),
    );
    let mut bad = open(&invalid, &d, "memory-png");
    bad.perform(Confirm, &invalid, &d, now, a).unwrap();
    assert!(bad.inbox.snapshot().is_none());
    let mut fresh = open(&text, &d, "memory");
    fresh.perform(Confirm, &text, &d, now, a).unwrap();
    assert_eq!(fresh.inbox.snapshot(), Some((text.text(), None)));
}

#[test]
fn the_same_receipt_number_cannot_authorize_a_second_window_or_restore_removed_pixels() {
    let d = Diagnostics::new(Scope::Normal);
    let peer = Diagnostics::new(Scope::Normal);
    let a = Appearance::default();
    let now = Instant::now();
    let report = Arc::new(
        FeedbackPreview::new("窗口切换", &d)
            .unwrap()
            .with_screenshot(Some(screenshot())),
    );
    let peer_report = Arc::new(
        FeedbackPreview::new("窗口切换", &peer)
            .unwrap()
            .with_screenshot(Some(screenshot())),
    );
    let mut trial = open(&report, &d, "memory-png");
    let mut other = open(&peer_report, &peer, "memory-png");
    trial.perform(Confirm, &report, &d, now, a).unwrap();
    other.perform(Confirm, &peer_report, &peer, now, a).unwrap();
    assert_eq!(trial.delivery.state(), other.delivery.state());
    other
        .delivery
        .access(&peer, |n, key| {
            assert_eq!(trial.inbox.lookup(key), Receipt::Absent);
            for action in [Reply, RemoveScreenshot, Close, Delete] {
                assert!(trial.inbox.request(n, key, action, now, a).is_none());
            }
        })
        .unwrap();
    assert!(trial.inbox.is_open() && trial.inbox.has_screenshot());
    trial
        .perform(RemoveScreenshot, &report, &d, now, a)
        .unwrap();
    trial
        .delivery
        .access(&d, |n, key| {
            assert!(
                trial
                    .inbox
                    .request(NonZeroU64::new(n.get() + 1).unwrap(), key, Delete, now, a)
                    .is_none()
            );
            assert_eq!(trial.inbox.receive(key, &report, now), Receipt::Received(n));
        })
        .unwrap();
    assert_eq!(trial.inbox.snapshot(), Some((report.text(), None)));
}

#[test]
fn attachment_and_report_deadlines_are_independent_and_closing_cannot_extend_them() {
    let d = Diagnostics::new(Scope::Normal);
    let a = Appearance::default();
    let now = Instant::now();
    let day = |n: u64| now + Duration::from_secs(86_400 * n);
    let report = Arc::new(
        FeedbackPreview::new("结案", &d)
            .unwrap()
            .with_screenshot(Some(screenshot())),
    );
    for (closed, deadline) in [(Some(1), 31), (Some(88), 90), (None, 90)] {
        let mut trial = open(&report, &d, "memory-png");
        trial.perform(Confirm, &report, &d, now, a).unwrap();
        for i in 1..deadline {
            if closed == Some(i) {
                trial.perform(Close, &report, &d, day(i), a).unwrap();
                assert!(!trial.actions(&report).contains(&Close));
            }
            trial.perform(Reply, &report, &d, day(i), a).unwrap();
            assert_eq!(trial.inbox.has_screenshot(), i < 7);
            assert!(trial.inbox.snapshot().is_some());
        }
        trial.perform(Reply, &report, &d, day(deadline), a).unwrap();
        assert!(trial.inbox.snapshot().is_none());
        assert_eq!(trial.delivery.state(), DeliveryState::Finished);
    }
}

#[test]
fn an_idle_receiver_cleanup_and_a_late_remove_never_report_the_wrong_outcome() {
    let owner = Diagnostics::new(Scope::Normal);
    let a = Appearance::default().with_english(true);
    let now = Instant::now();
    let day = |n: u64| now + Duration::from_secs(86_400 * n);
    let report = Arc::new(
        FeedbackPreview::new("到期", &owner)
            .unwrap()
            .with_screenshot(Some(screenshot())),
    );
    let mut trial = open(&report, &owner, "memory-png");
    trial.perform(Confirm, &report, &owner, now, a).unwrap();
    assert_eq!(trial.inbox.next_cleanup(), Some(day(7)));
    let status = trial
        .perform(RemoveScreenshot, &report, &owner, day(7), a)
        .unwrap();
    assert!(status.contains("expired"));
    assert!(!status.contains("deleted"));
    assert_eq!(trial.inbox.snapshot(), Some((report.text(), None)));
    assert_eq!(trial.inbox.next_cleanup(), Some(day(90)));
    trial.perform(Close, &report, &owner, day(9), a).unwrap();
    assert_eq!(trial.inbox.next_cleanup(), Some(day(39)));
    assert!(trial.cleanup(day(38), a).is_none());
    assert!(trial.cleanup(day(39), a).unwrap().contains("expired"));
    assert!(trial.inbox.snapshot().is_none() && trial.inbox.next_cleanup().is_none());
    assert!(trial.actions(&report).is_empty());
    assert_eq!(trial.delivery.access(&owner, |_, _| ()), None);

    let mut missed = open(&report, &owner, "memory-png");
    missed
        .perform(LoseReceipt, &report, &owner, now, a)
        .unwrap();
    assert!(missed.cleanup(day(91), a).unwrap().contains("expired"));
    assert_eq!(missed.delivery.state(), DeliveryState::Finished);
    assert!(missed.inbox.snapshot().is_none() && missed.inbox.next_cleanup().is_none());
}
