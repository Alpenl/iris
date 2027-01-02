use super::*;
use crate::diagnostics::Fault;

fn review(owner: &Diagnostics, image: Option<Arc<[u8]>>) -> Arc<FeedbackPreview> {
    Arc::new(
        FeedbackPreview::new("窗口缩放", owner)
            .unwrap()
            .with_screenshot(image),
    )
}

#[test]
fn only_the_confirmed_window_and_snapshot_can_hand_off_or_query_a_receipt() {
    let mut owner = Diagnostics::new(Scope::Normal);
    let peer = Diagnostics::new(Scope::Normal);
    let report = review(&owner, None);
    for scope in [Scope::Private, Scope::Safe] {
        let restricted = Diagnostics::new(scope);
        let restricted_report = review(&restricted, None);
        assert!(Delivery::new(&restricted_report, &restricted, Reception::Text).is_none());
    }
    let mut tx = Delivery::new(&report, &owner, Reception::Text).unwrap();
    assert!(tx.can_confirm(&report));
    assert!(!tx.can_confirm(&review(&owner, None)));
    assert_eq!(tx.confirm(&report, &peer, |_, _| panic!()), None);
    assert_eq!(
        tx.confirm(&review(&owner, None), &owner, |_, _| panic!()),
        None
    );
    let mut secret = None;
    assert_eq!(
        tx.confirm(&report, &owner, |key, actual| {
            assert!(std::ptr::eq(actual, report.as_ref()));
            secret = Some(key.clone());
            Receipt::Unknown
        }),
        Some(DeliveryState::CheckReceipt)
    );
    let secret = secret.unwrap();
    assert_eq!(tx.check(&peer, |_| panic!()), None);
    assert_eq!(tx.access(&owner, |_, _| ()), None);
    assert_eq!(
        tx.check(&owner, |_| Receipt::Unknown),
        Some(DeliveryState::CheckReceipt)
    );
    assert_eq!(tx.confirm(&report, &owner, |_, _| panic!()), None);
    let number = NonZeroU64::new(77).unwrap();
    assert_eq!(
        tx.check(&owner, |key| {
            assert!(key == &secret);
            Receipt::Received(number)
        }),
        Some(DeliveryState::Received(number))
    );
    assert_eq!(tx.confirm(&report, &owner, |_, _| panic!()), None);
    assert_eq!(tx.access(&peer, |_, _| ()), None);
    assert_eq!(
        tx.access(&owner, |n, key| n == number && key == &secret),
        Some(true)
    );
    owner.close();
    assert_eq!(tx.state(), DeliveryState::Finished);
    assert_eq!(tx.access(&owner, |_, _| ()), None);
    assert!(Delivery::new(&report, &owner, Reception::Text).is_none());
}

#[test]
fn absent_lookup_needs_a_new_choice_and_refusals_do_not_reuse_private_credentials() {
    let owner = Diagnostics::new(Scope::Normal);
    let report = review(&owner, None);
    let mut tx = Delivery::new(&report, &owner, Reception::Text).unwrap();
    let mut keys = Vec::new();
    for response in [
        Receipt::Unknown,
        Receipt::Absent,
        Receipt::Received(NonZeroU64::MIN),
    ] {
        assert!(tx.can_confirm(&report));
        tx.confirm(&report, &owner, |key, _| {
            assert!(!keys.contains(key));
            keys.push(key.clone());
            response
        })
        .unwrap();
        if response == Receipt::Unknown {
            assert!(!tx.can_confirm(&report));
            assert_eq!(
                tx.check(&owner, |_| Receipt::Absent),
                Some(DeliveryState::Ready)
            );
        }
    }
    assert_eq!(keys.len(), 3);
    tx.finish();
    assert_eq!(tx.state(), DeliveryState::Finished);
    assert_eq!(tx.access(&owner, |_, _| ()), None);
    assert_eq!(tx.check(&owner, |_| panic!()), None);
    assert_eq!(tx.confirm(&report, &owner, |_, _| panic!()), None);
}

#[test]
fn revocation_and_disabled_or_oversized_images_never_trigger_a_text_only_fallback() {
    let mut owner = Diagnostics::new(Scope::Normal);
    let png: Arc<[u8]> = Arc::from(&b"approved pixels"[..]);
    for (reception, image) in [
        (Reception::Text, png.clone()),
        (Reception::TextAndScreenshot, Arc::from([])),
        (
            Reception::TextAndScreenshot,
            Arc::from(vec![1; FeedbackPreview::MAX_SCREENSHOT_BYTES + 1]),
        ),
    ] {
        let report = review(&owner, Some(image));
        let mut tx = Delivery::new(&report, &owner, reception).unwrap();
        assert!(!tx.can_confirm(&report));
        assert_eq!(tx.confirm(&report, &owner, |_, _| panic!()), None);
    }
    owner.record_error(Fault::Render);
    let mut report = FeedbackPreview::new("显示错误", &owner).unwrap();
    assert!(report.include_errors(&owner));
    let picture = Arc::downgrade(&png);
    let report = Arc::new(report.with_screenshot(Some(png)));
    let mut tx = Delivery::new(&report, &owner, Reception::TextAndScreenshot).unwrap();
    assert!(tx.can_confirm(&report));
    owner.clear_local();
    owner.record_error(Fault::Render);
    assert_eq!(tx.confirm(&report, &owner, |_, _| panic!()), None);
    assert!(!tx.can_confirm(&report));
    assert!(Delivery::new(&report, &owner, Reception::TextAndScreenshot).is_none());
    drop(report);
    assert!(picture.upgrade().is_none());
}

#[test]
fn an_unknown_receipt_retains_no_text_or_pixels_when_the_review_is_removed() {
    let owner = Diagnostics::new(Scope::Normal);
    let png: Arc<[u8]> = Arc::from(vec![7; FeedbackPreview::MAX_SCREENSHOT_BYTES]);
    let picture = Arc::downgrade(&png);
    let report = review(&owner, Some(png));
    let snapshot = Arc::downgrade(&report);
    let mut tx = Delivery::new(&report, &owner, Reception::TextAndScreenshot).unwrap();
    assert_eq!(
        tx.confirm(&report, &owner, |_, actual| {
            assert_eq!(actual.screenshot(), report.screenshot());
            Receipt::Unknown
        }),
        Some(DeliveryState::CheckReceipt)
    );
    drop(report);
    assert!(snapshot.upgrade().is_none());
    assert!(picture.upgrade().is_none());
    assert_eq!(
        tx.check(&owner, |_| Receipt::Absent),
        Some(DeliveryState::Ready)
    );
    assert!(!tx.can_confirm(&review(&owner, None)));
}
