//! Local comparisons use synthetic, already-paired IDs. The adapter only
//! sees opaque change IDs and the original, device-bound dispatch slot.
use super::*;
use crate::account::sync::{Batch, Cost, Quota};

fn queue(a: &mut Account, row: LocalRow, now: Instant) -> Result<Batch, PreviewError> {
    compare(a, &[row], &[], now)?.confirm_pending(
        a,
        at(4),
        at(8),
        now,
        Quota { used: 0, limit: 1 },
        &[Cost {
            change: row.change.unwrap(),
            previous: 0,
            next: 1,
        }],
    )
}

#[test]
fn delayed_retry_cannot_change_the_position_or_the_session_under_a_parked_id() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let original = edit(progress(1, 3_600_000), 7);
    let _held = queue(&mut a, original, now).unwrap();
    a.pause_sync();
    for changed in [progress(1, 300_000), progress(2, 3_600_000)] {
        assert!(matches!(
            queue(&mut a, edit(changed, 7), now),
            Err(PreviewError::InconsistentRecord)
        ));
        assert_eq!(a.pending_count(now), Some(1));
    }
    let retry = queue(&mut a, original, now).unwrap();
    let (delivery, ack) = retry
        .dispatch(&a, at(4), at(8), now, |_, ids| accepted(9, ids))
        .unwrap();
    delivery
        .acknowledge(&mut a, at(4), at(8), now, ack, |ack| ack.changes == [id(7)])
        .unwrap();
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn a_tombstone_cannot_confirm_an_earlier_add_with_the_same_id_and_base() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let add = edit(favorite(true), 7);
    let _held = queue(&mut a, add, now).unwrap();
    assert!(a.logout().is_some());
    let _other = login(&mut a, 11, now);
    assert_eq!(a.pending_count(now), Some(0));
    assert!(a.logout().is_some());
    let _fresh = login(&mut a, 10, now);
    let tombstone = edit(favorite(false), 7);
    let remote = [RemoteRow {
        record: tombstone.record,
        revision: id(6),
    }];
    let forged = compare(&a, &[tombstone], &remote, now).unwrap();
    let mut commits = 0;
    let result = forged.merge(&mut a, at(4), at(8), now, &[], |_| {
        commits += 1;
        Some(id(5))
    });
    assert_eq!(commits, 0);
    assert!(matches!(result, Err(PreviewError::InconsistentRecord)));
    assert_eq!(a.pending_count(now), Some(1));
    let correct = compare(&a, &[add], &remote, now).unwrap();
    assert_eq!(correct.review(&a, now).unwrap().conflicts(), 1);
}

#[test]
fn keeping_a_queued_rewatch_replaces_its_id_only_after_the_local_commit() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let rewatch = edit(progress(2, 300_000), 3);
    let old = queue(&mut a, rewatch, now).unwrap();
    let remote = [RemoteRow {
        record: progress(1, 3_600_000),
        revision: id(6),
    }];
    let decision = [(rewatch.record.key, Resolution::Local { change: id(9) })];
    let plan = compare(&a, &[rewatch], &remote, now).unwrap();
    assert!(matches!(
        plan.merge(&mut a, at(4), at(8), now, &decision, |_| None),
        Err(PreviewError::CommitFailed)
    ));
    assert_eq!(a.pending_count(now), Some(1));
    let (delivery, ack) = old
        .dispatch(&a, at(4), at(8), now, |_, ids| {
            assert_eq!(ids, [id(3)]);
            accepted(9, ids)
        })
        .unwrap();
    let changed = LocalRow {
        base: Some(id(6)),
        change: Some(id(9)),
        ..rewatch
    };
    let plan = compare(&a, &[rewatch], &remote, now).unwrap();
    plan.merge(&mut a, at(4), at(8), now, &decision, |rows| {
        assert!(rows[0].local == changed);
        Some(id(5))
    })
    .unwrap();
    assert!(matches!(
        delivery.acknowledge(&mut a, at(4), at(8), now, ack, |_| panic!()),
        Err(PreviewError::Stale)
    ));
    assert_eq!(a.pending_count(now), Some(1));
    let plan = preview(
        &a,
        a.lease(Authority::Iris(space(10)), now).unwrap(),
        CATEGORIES,
        Snapshot {
            stamp: at(5),
            rows: &[changed],
            coverage: Coverage::Full,
        },
        Snapshot {
            stamp: at(8),
            rows: &remote,
            coverage: Coverage::Full,
        },
        now,
    )
    .unwrap();
    let next = plan
        .confirm_pending(
            &mut a,
            at(5),
            at(8),
            now,
            Quota { used: 1, limit: 1 },
            &[Cost {
                change: id(9),
                previous: 1,
                next: 1,
            }],
        )
        .unwrap();
    assert_eq!(a.pending_count(now), Some(1));
    let (delivery, ack) = next
        .dispatch(&a, at(5), at(8), now, |_, ids| accepted(9, ids))
        .unwrap();
    delivery
        .acknowledge(&mut a, at(5), at(8), now, ack, |ack| ack.changes == [id(9)])
        .unwrap();
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn broken_costs_cannot_cancel_a_valid_in_flight_change() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let original = edit(progress(1, 3_600_000), 7);
    let batch = queue(&mut a, original, now).unwrap();
    let (delivery, response) = batch
        .dispatch(&a, at(4), at(8), now, |_, ids| accepted(9, ids))
        .unwrap();

    let bad = compare(&a, &[original], &[], now).unwrap().confirm_pending(
        &mut a,
        at(4),
        at(8),
        now,
        quota(0, 1),
        &[],
    );
    assert_eq!(bad.err(), Some(PreviewError::InconsistentRecord));
    delivery
        .acknowledge(&mut a, at(4), at(8), now, response, |ack| {
            ack.changes == [id(7)]
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn replacing_a_parked_offline_edit_keeps_one_pending_position() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let original = edit(progress(1, 3_600_000), 7);
    let first = queue(&mut a, original, now).unwrap();
    a.pause_sync();
    let later = edit(progress(2, 300_000), 8);
    let next = preview(
        &a,
        a.lease(Authority::Iris(space(10)), now).unwrap(),
        CATEGORIES,
        snap(at(5), &[later]),
        snap(at(8), &[]),
        now,
    )
    .unwrap()
    .confirm_pending(&mut a, at(5), at(8), now, quota(0, 1), &[cost(8, 0, 1)])
    .unwrap();
    assert_eq!(a.pending_count(now), Some(1));
    assert_eq!(
        first.dispatch(&a, at(4), at(8), now, |_, _| panic!()).err(),
        Some(PreviewError::Stale)
    );
    let (delivery, response) = next
        .dispatch(&a, at(5), at(8), now, |_, ids| accepted(9, ids))
        .unwrap();
    delivery
        .acknowledge(&mut a, at(5), at(8), now, response, |ack| {
            ack.changes == [id(8)]
        })
        .unwrap();
    assert_eq!(a.pending_count(now), Some(0));
}

#[test]
fn only_a_new_committed_head_can_advance_the_local_receipt() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let original = edit(progress(1, 3_600_000), 7);
    for head in [7, 8] {
        let batch = queue(&mut a, original, now).unwrap();
        let (delivery, response) = batch
            .dispatch(&a, at(4), at(8), now, |_, ids| accepted(head, ids))
            .unwrap();
        assert_eq!(
            delivery.acknowledge(&mut a, at(4), at(8), now, response, |_| panic!()),
            Err(PreviewError::Stale)
        );
        assert_eq!(a.pending_count(now), Some(1));
    }
    let batch = queue(&mut a, original, now).unwrap();
    let (delivery, response) = batch
        .dispatch(&a, at(4), at(8), now, |_, ids| accepted(11, ids))
        .unwrap();
    delivery
        .acknowledge(&mut a, at(4), at(8), now, response, |ack| {
            ack.revision == id(11)
        })
        .unwrap();
    assert_eq!(
        compare_at(&a, &[], snap(at(10), &[]), now).err(),
        Some(PreviewError::Stale)
    );
    assert!(compare_at(&a, &[], snap(at(11), &[]), now).is_ok());
}

#[test]
fn cancelling_a_local_add_only_retires_it_after_a_confirmed_full_pull() {
    let now = Instant::now();
    let mut a = profile();
    let _lease = login(&mut a, 10, now);
    let add = edit(favorite(true), 7);
    let _original = queue(&mut a, add, now).unwrap();
    a.pause_sync();
    let removed = edit(favorite(false), 8);
    let plan = compare(&a, &[removed], &[], now).unwrap();
    assert_eq!(
        plan.review(&a, now).unwrap().rows[0].decision,
        Decision::Equivalent
    );
    assert_eq!(a.pending_count(now), Some(1));
    assert!(matches!(
        plan.merge(&mut a, at(4), at(8), now, &[], |_| None),
        Err(PreviewError::CommitFailed)
    ));
    assert_eq!(a.pending_count(now), Some(1));
    let plan = compare(&a, &[removed], &[], now).unwrap();
    plan.merge(&mut a, at(4), at(8), now, &[], |rows| {
        assert!(rows[0].local.record == removed.record);
        assert!(rows[0].local.change.is_none());
        Some(id(5))
    })
    .unwrap();
    assert_eq!(a.pending_count(now), Some(0));

    // A server that lost an already paired item cannot cancel a local delete.
    let paired = LocalRow {
        base: Some(id(6)),
        ..removed
    };
    let plan = compare(&a, &[paired], &[], now).unwrap();
    plan.merge(&mut a, at(4), at(8), now, &[], |rows| {
        assert!(rows[0].local == paired);
        Some(id(5))
    })
    .unwrap();
}
